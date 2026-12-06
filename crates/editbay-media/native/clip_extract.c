#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavformat/avformat.h>
#include <libavutil/audio_fifo.h>
#include <libavutil/channel_layout.h>
#include <libavutil/imgutils.h>
#include <libavutil/mathematics.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

#include "eb_input.h"

#define EB_ERR_STREAM_COPY_UNSUPPORTED (-20002)
#define EB_ERR_DISK_FULL (-20005)

#define EB_OUT_IO_BUF (256 * 1024)
#define EB_MAX_EXTRADATA_BYTES (1024 * 1024)
#define EB_MAX_COPY_PACKETS 5000000ULL
#define EB_PRE_IDR_AUDIO_CAP 64
#define EB_MAX_PIXELS 67108864LL
#define EB_MAX_DIM 8192
#define EB_MAX_FIFO_SAMPLES (48000 * 10)
#define EB_MAX_AUDIO_CHANNELS 64
#define EB_MAX_AUDIO_RATE 768000

typedef struct {
    int64_t actual_start_tick;
    int64_t actual_end_tick;
    int64_t out_duration_ticks;
    uint64_t video_frames;
    uint64_t audio_packets;
    uint32_t src_width;
    uint32_t src_height;
    uint32_t out_width;
    uint32_t out_height;
    int32_t out_tb_num;
    int32_t out_tb_den;
    int32_t out_fps_num;
    int32_t out_fps_den;
    int32_t has_audio;
    int32_t padded_odd_dim;
    int32_t actual_mode;
} EBClipExtractResult;

typedef struct {
    EBInput input;
    int video_stream;
    int audio_stream;
    int broken;
} EBClipExtractor;

/* ---------------- FD-only Output + faststart io_open ---------------- */

typedef struct {
    int fd;
    int64_t pos;
    int64_t size;
    int last_errno;
    EBCancel *cancel;
} EBOutput;

typedef struct {
    int fd;
    int64_t pos;
    EBCancel *cancel;
} EBOutReader;

static int map_output_errno(int err) {
    if (err == ENOSPC || err == EDQUOT) {
        return EB_ERR_DISK_FULL;
    }
    return AVERROR(err);
}

static int eb_out_read(void *opaque, uint8_t *buf, int length) {
    EBOutput *o = (EBOutput *)opaque;
    if (!o || !buf || length <= 0) return AVERROR(EINVAL);
    if (eb_cancelled(o->cancel)) return AVERROR_EXIT;
    if (o->pos < 0 || o->pos > INT64_MAX - length) return AVERROR(EINVAL);
    for (;;) {
        ssize_t got = pread(o->fd, buf, (size_t)length, (off_t)o->pos);
        if (got > 0) {
            o->pos += got;
            return (int)got;
        }
        if (got == 0) return AVERROR_EOF;
        if (errno == EINTR) {
            if (eb_cancelled(o->cancel)) return AVERROR_EXIT;
            continue;
        }
        o->last_errno = errno;
        return AVERROR(errno);
    }
}

static int eb_out_write(void *opaque, const uint8_t *buf, int length) {
    EBOutput *o = (EBOutput *)opaque;
    if (!o || !buf || length <= 0) return AVERROR(EINVAL);
    if (eb_cancelled(o->cancel)) return AVERROR_EXIT;
    if (o->pos < 0 || o->pos > INT64_MAX - length) return AVERROR(EINVAL);
    int written = 0;
    while (written < length) {
        if (eb_cancelled(o->cancel)) return AVERROR_EXIT;
        ssize_t n = pwrite(o->fd, buf + written, (size_t)(length - written), (off_t)(o->pos + written));
        if (n > 0) {
            written += (int)n;
            continue;
        }
        if (n < 0 && errno == EINTR) continue;
        int err = (n < 0) ? errno : EIO;
        o->last_errno = err;
        return AVERROR(err);
    }
    o->pos += written;
    if (o->pos > o->size) o->size = o->pos;
    return written;
}

static int64_t eb_out_seek(void *opaque, int64_t offset, int whence) {
    EBOutput *o = (EBOutput *)opaque;
    if (!o) return AVERROR(EINVAL);
    if (eb_cancelled(o->cancel)) return AVERROR_EXIT;
    if (whence == AVSEEK_SIZE) {
        struct stat st;
        if (fstat(o->fd, &st) != 0) {
            o->last_errno = errno;
            return AVERROR(errno);
        }
        return (int64_t)st.st_size;
    }
    int w = whence & ~AVSEEK_FORCE;
    int64_t base = 0;
    if (w == SEEK_SET) {
        base = 0;
    } else if (w == SEEK_CUR) {
        base = o->pos;
    } else if (w == SEEK_END) {
        struct stat st;
        if (fstat(o->fd, &st) != 0) {
            o->last_errno = errno;
            return AVERROR(errno);
        }
        base = (int64_t)st.st_size;
    } else {
        return AVERROR(EINVAL);
    }
    if ((offset > 0 && base > INT64_MAX - offset) || (offset < 0 && base < -offset)) {
        return AVERROR(EINVAL);
    }
    int64_t next = base + offset;
    if (next < 0) return AVERROR(EINVAL);
    o->pos = next;
    return next;
}

static int eb_out_reader_read(void *opaque, uint8_t *buf, int length) {
    EBOutReader *r = (EBOutReader *)opaque;
    if (!r || !buf || length <= 0) return AVERROR(EINVAL);
    if (eb_cancelled(r->cancel)) return AVERROR_EXIT;
    if (r->pos < 0 || r->pos > INT64_MAX - length) return AVERROR(EINVAL);
    for (;;) {
        ssize_t got = pread(r->fd, buf, (size_t)length, (off_t)r->pos);
        if (got > 0) {
            r->pos += got;
            return (int)got;
        }
        if (got == 0) return AVERROR_EOF;
        if (errno == EINTR) {
            if (eb_cancelled(r->cancel)) return AVERROR_EXIT;
            continue;
        }
        return AVERROR(errno);
    }
}

static int64_t eb_out_reader_seek(void *opaque, int64_t offset, int whence) {
    EBOutReader *r = (EBOutReader *)opaque;
    if (!r) return AVERROR(EINVAL);
    if (eb_cancelled(r->cancel)) return AVERROR_EXIT;
    if (whence == AVSEEK_SIZE) {
        struct stat st;
        if (fstat(r->fd, &st) != 0) return AVERROR(errno);
        return (int64_t)st.st_size;
    }
    int w = whence & ~AVSEEK_FORCE;
    int64_t base = 0;
    if (w == SEEK_SET) {
        base = 0;
    } else if (w == SEEK_CUR) {
        base = r->pos;
    } else if (w == SEEK_END) {
        struct stat st;
        if (fstat(r->fd, &st) != 0) return AVERROR(errno);
        base = (int64_t)st.st_size;
    } else {
        return AVERROR(EINVAL);
    }
    if ((offset > 0 && base > INT64_MAX - offset) || (offset < 0 && base < -offset)) {
        return AVERROR(EINVAL);
    }
    int64_t next = base + offset;
    if (next < 0) return AVERROR(EINVAL);
    r->pos = next;
    return next;
}

static int eb_out_io_open(AVFormatContext *s, AVIOContext **pb, const char *url,
    int flags, AVDictionary **options) {
    (void)url;
    (void)options;
    if (!s || !pb || !s->opaque) return AVERROR(EACCES);
    if ((flags & AVIO_FLAG_WRITE) != 0 || (flags & AVIO_FLAG_READ) == 0) {
        return AVERROR(EACCES);
    }
    EBOutput *o = (EBOutput *)s->opaque;
    int dup_fd = fcntl(o->fd, F_DUPFD_CLOEXEC, 0);
    if (dup_fd < 0) return AVERROR(errno);
    EBOutReader *r = calloc(1, sizeof(*r));
    if (!r) {
        close(dup_fd);
        return AVERROR(ENOMEM);
    }
    r->fd = dup_fd;
    r->pos = 0;
    r->cancel = o->cancel;
    uint8_t *buf = av_malloc(EB_OUT_IO_BUF);
    if (!buf) {
        close(dup_fd);
        free(r);
        return AVERROR(ENOMEM);
    }
    AVIOContext *io = avio_alloc_context(buf, EB_OUT_IO_BUF, 0, r,
        eb_out_reader_read, NULL, eb_out_reader_seek);
    if (!io) {
        av_free(buf);
        close(dup_fd);
        free(r);
        return AVERROR(ENOMEM);
    }
    *pb = io;
    return 0;
}

static int eb_out_io_close2(AVFormatContext *s, AVIOContext *pb) {
    (void)s;
    if (!pb) return 0;
    EBOutReader *r = (EBOutReader *)pb->opaque;
    if (r) {
        if (r->fd >= 0) close(r->fd);
        free(r);
    }
    av_freep(&pb->buffer);
    avio_context_free(&pb);
    return 0;
}

static int eb_output_open(EBOutput *o, int output_fd, EBCancel *cancel, AVFormatContext **out_fmt) {
    memset(o, 0, sizeof(*o));
    o->fd = -1;
    o->cancel = cancel;
    *out_fmt = NULL;

    struct stat st;
    if (fstat(output_fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size != 0) {
        return AVERROR(EINVAL);
    }
    int dup_fd = fcntl(output_fd, F_DUPFD_CLOEXEC, 0);
    if (dup_fd < 0) return AVERROR(errno);
    o->fd = dup_fd;

    AVFormatContext *fmt = NULL;
    int ret = avformat_alloc_output_context2(&fmt, NULL, "mp4", NULL);
    if (ret < 0 || !fmt) {
        close(o->fd);
        o->fd = -1;
        return ret < 0 ? ret : AVERROR(ENOMEM);
    }
    fmt->url = av_strdup("fd://clip.mp4");
    if (!fmt->url) {
        avformat_free_context(fmt);
        close(o->fd);
        o->fd = -1;
        return AVERROR(ENOMEM);
    }
    uint8_t *buf = av_malloc(EB_OUT_IO_BUF);
    if (!buf) {
        avformat_free_context(fmt);
        close(o->fd);
        o->fd = -1;
        return AVERROR(ENOMEM);
    }
    fmt->pb = avio_alloc_context(buf, EB_OUT_IO_BUF, 1, o, eb_out_read, eb_out_write, eb_out_seek);
    if (!fmt->pb) {
        av_free(buf);
        avformat_free_context(fmt);
        close(o->fd);
        o->fd = -1;
        return AVERROR(ENOMEM);
    }
    fmt->flags |= AVFMT_FLAG_CUSTOM_IO;
    fmt->opaque = o;
    fmt->io_open = eb_out_io_open;
    fmt->io_close2 = eb_out_io_close2;
    fmt->interrupt_callback.callback = eb_input_interrupted;
    fmt->interrupt_callback.opaque = cancel;
    *out_fmt = fmt;
    return 0;
}

static void eb_output_close(EBOutput *o, AVFormatContext **out_fmt) {
    if (out_fmt && *out_fmt) {
        if ((*out_fmt)->pb) {
            av_freep(&(*out_fmt)->pb->buffer);
            avio_context_free(&(*out_fmt)->pb);
        }
        avformat_free_context(*out_fmt);
        *out_fmt = NULL;
    }
    if (o && o->fd >= 0) {
        close(o->fd);
        o->fd = -1;
    }
}

/* ---------------- Helpers ---------------- */

static int checked_sub_i64(int64_t a, int64_t b, int64_t *out) {
    __int128 diff = (__int128)a - (__int128)b;
    if (diff < (__int128)INT64_MIN || diff > (__int128)INT64_MAX) return -1;
    *out = (int64_t)diff;
    return 0;
}

static int copy_display_matrix(AVCodecParameters *dst, const AVCodecParameters *src) {
    const AVPacketSideData *sd = av_packet_side_data_get(
        src->coded_side_data, src->nb_coded_side_data, AV_PKT_DATA_DISPLAYMATRIX);
    if (!sd || sd->size == 0) return 0;
    AVPacketSideData *added = av_packet_side_data_new(
        &dst->coded_side_data, &dst->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX, sd->size, 0);
    if (!added) return AVERROR(ENOMEM);
    memcpy(added->data, sd->data, sd->size);
    return 0;
}

static void reset_input_streams(EBClipExtractor *ex) {
    AVFormatContext *fmt = ex->input.format;
    if (!fmt) return;
    if (fmt->pb) {
        fmt->pb->eof_reached = 0;
        fmt->pb->error = 0;
    }
    for (unsigned i = 0; i < fmt->nb_streams; i++) {
        if ((int)i == ex->video_stream || (int)i == ex->audio_stream) {
            fmt->streams[i]->discard = AVDISCARD_DEFAULT;
        } else {
            fmt->streams[i]->discard = AVDISCARD_ALL;
        }
    }
}

static int seek_input_backward(AVFormatContext *fmt, int video_stream, int64_t target_ts) {
    int ret = avformat_seek_file(fmt, video_stream, INT64_MIN, target_ts, target_ts, 0);
    if (ret < 0) {
        ret = av_seek_frame(fmt, video_stream, target_ts, AVSEEK_FLAG_BACKWARD);
    }
    return ret;
}

static void write_reason(char *buf, size_t cap, const char *msg) {
    if (!buf || cap == 0) return;
    snprintf(buf, cap, "%s", msg ? msg : "");
}

/* ---------------- Extractor lifecycle ---------------- */

EBClipExtractor *eb_clip_extractor_open(
    int input_fd, const char *label, int video_stream, int audio_stream,
    EBCancel *cancel, int *error_out) {
    if (error_out) *error_out = 0;
    EBClipExtractor *ex = calloc(1, sizeof(*ex));
    if (!ex) {
        if (error_out) *error_out = AVERROR(ENOMEM);
        return NULL;
    }
    ex->video_stream = video_stream;
    ex->audio_stream = audio_stream;

    EBInputOptions opts = {
        .avio_buffer_bytes = 1024 * 1024,
        .max_index_size = 0,
        .fadvise_sequential = 0,
        .fadvise_dontneed_on_close = 1,
    };
    int ret = eb_input_open_opts(&ex->input, input_fd, label, cancel, &opts);
    if (ret < 0) {
        free(ex);
        if (error_out) *error_out = ret;
        return NULL;
    }
    AVFormatContext *fmt = ex->input.format;
    if (video_stream < 0 || (unsigned)video_stream >= fmt->nb_streams ||
        fmt->streams[video_stream]->codecpar->codec_type != AVMEDIA_TYPE_VIDEO) {
        eb_input_close(&ex->input);
        free(ex);
        if (error_out) *error_out = AVERROR_STREAM_NOT_FOUND;
        return NULL;
    }
    if (audio_stream >= 0) {
        if ((unsigned)audio_stream >= fmt->nb_streams ||
            fmt->streams[audio_stream]->codecpar->codec_type != AVMEDIA_TYPE_AUDIO) {
            ex->audio_stream = -1;
        }
    }
    reset_input_streams(ex);
    return ex;
}

void eb_clip_extractor_close(EBClipExtractor *ex) {
    if (!ex) return;
    eb_input_close(&ex->input);
    free(ex);
}

int eb_clip_extractor_is_broken(const EBClipExtractor *ex) {
    return (!ex || ex->broken) ? 1 : 0;
}

int eb_clip_extractor_seed_keyframes(EBClipExtractor *ex,
    const int64_t *pts, const int64_t *dts, const int64_t *pos, uint32_t count) {
    if (!ex || !ex->input.format) return AVERROR(EINVAL);
    if (count == 0) return 0;
    AVStream *st = ex->input.format->streams[ex->video_stream];
    if (avformat_index_get_entries_count(st) > 0) return 0;
    for (uint32_t i = 0; i < count; i++) {
        if (pos[i] < 0) continue;
        int64_t ts = (dts[i] != AV_NOPTS_VALUE) ? dts[i] : pts[i];
        if (ts == AV_NOPTS_VALUE) continue;
        av_add_index_entry(st, pos[i], ts, 0, 0, AVINDEX_KEYFRAME);
    }
    return 0;
}

int eb_clip_extractor_can_copy(const EBClipExtractor *ex, char *reason_buf, size_t reason_cap) {
    if (!ex || !ex->input.format) {
        write_reason(reason_buf, reason_cap, "extractor not initialized");
        return 0;
    }
    const AVCodecParameters *vp = ex->input.format->streams[ex->video_stream]->codecpar;
    if (vp->extradata_size < 0 || vp->extradata_size > EB_MAX_EXTRADATA_BYTES) {
        write_reason(reason_buf, reason_cap, "video extradata size exceeds safe limit");
        return 0;
    }
    switch (vp->codec_id) {
        case AV_CODEC_ID_H264:
            if (!vp->extradata || vp->extradata_size < 7 || vp->extradata[0] != 1) {
                write_reason(reason_buf, reason_cap, "H.264 stream lacks MP4 avcC extradata (Annex-B requires re-encode)");
                return 0;
            }
            break;
        case AV_CODEC_ID_HEVC:
            if (!vp->extradata || vp->extradata_size < 23 || vp->extradata[0] != 1) {
                write_reason(reason_buf, reason_cap, "HEVC stream lacks MP4 hvcC extradata (Annex-B requires re-encode)");
                return 0;
            }
            break;
        case AV_CODEC_ID_MPEG4:
        case AV_CODEC_ID_AV1:
            break;
        default:
            write_reason(reason_buf, reason_cap, "video codec is not MP4 stream-copy compatible");
            return 0;
    }

    if (ex->audio_stream >= 0) {
        const AVCodecParameters *ap = ex->input.format->streams[ex->audio_stream]->codecpar;
        if (ap->extradata_size < 0 || ap->extradata_size > EB_MAX_EXTRADATA_BYTES) {
            write_reason(reason_buf, reason_cap, "audio extradata size exceeds safe limit");
            return 0;
        }
        switch (ap->codec_id) {
            case AV_CODEC_ID_AAC:
                if ((!ap->extradata || ap->extradata_size == 0) &&
                    !av_bsf_get_by_name("aac_adtstoasc")) {
                    write_reason(reason_buf, reason_cap, "ADTS AAC requires aac_adtstoasc bitstream filter");
                    return 0;
                }
                break;
            case AV_CODEC_ID_MP3:
                break;
            default:
                write_reason(reason_buf, reason_cap, "audio codec is not MP4 stream-copy compatible");
                return 0;
        }
    }
    write_reason(reason_buf, reason_cap, "");
    return 1;
}

/* ---------------- Stream Copy Extractor ---------------- */

static int write_audio_copy_pkt(
    AVFormatContext *out_fmt, AVStream *in_a, AVStream *out_a,
    AVBSFContext *audio_bsf, AVPacket *pkt, int64_t audio_origin,
    int64_t *last_a_dts, uint64_t *audio_packets) {
    int64_t a_pts = (pkt->pts != AV_NOPTS_VALUE) ? pkt->pts : pkt->dts;
    int64_t a_dts = (pkt->dts != AV_NOPTS_VALUE) ? pkt->dts : a_pts;
    if (a_pts == AV_NOPTS_VALUE || a_pts < audio_origin) return 0;

    int64_t rel_pts = 0, rel_dts = 0;
    if (checked_sub_i64(a_pts, audio_origin, &rel_pts) < 0 ||
        checked_sub_i64(a_dts, audio_origin, &rel_dts) < 0) {
        return AVERROR(EINVAL);
    }
    if (rel_dts < 0) rel_dts = 0;
    if (rel_pts < rel_dts) rel_pts = rel_dts;

    if (audio_bsf) {
        pkt->pts = rel_pts;
        pkt->dts = rel_dts;
        int ret = av_bsf_send_packet(audio_bsf, pkt);
        if (ret < 0) return ret;
        AVPacket *filtered = av_packet_alloc();
        if (!filtered) return AVERROR(ENOMEM);
        for (;;) {
            ret = av_bsf_receive_packet(audio_bsf, filtered);
            if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
                ret = 0;
                break;
            }
            if (ret < 0) break;
            av_packet_rescale_ts(filtered, in_a->time_base, out_a->time_base);
            if (*last_a_dts != AV_NOPTS_VALUE && filtered->dts <= *last_a_dts) {
                filtered->dts = *last_a_dts + 1;
                if (filtered->pts < filtered->dts) filtered->pts = filtered->dts;
            }
            *last_a_dts = filtered->dts;
            filtered->stream_index = out_a->index;
            filtered->pos = -1;
            ret = av_interleaved_write_frame(out_fmt, filtered);
            av_packet_unref(filtered);
            if (ret < 0) break;
            (*audio_packets)++;
        }
        av_packet_free(&filtered);
        return ret;
    }

    pkt->pts = rel_pts;
    pkt->dts = rel_dts;
    av_packet_rescale_ts(pkt, in_a->time_base, out_a->time_base);
    if (*last_a_dts != AV_NOPTS_VALUE && pkt->dts <= *last_a_dts) {
        pkt->dts = *last_a_dts + 1;
        if (pkt->pts < pkt->dts) pkt->pts = pkt->dts;
    }
    *last_a_dts = pkt->dts;
    pkt->stream_index = out_a->index;
    pkt->pos = -1;
    int ret = av_interleaved_write_frame(out_fmt, pkt);
    if (ret == 0) (*audio_packets)++;
    return ret;
}

int eb_clip_extract_copy(
    EBClipExtractor *ex, int output_fd,
    int64_t target_kf_pts, int64_t end_tick, int64_t nominal_frame_ticks,
    int32_t fps_num, int32_t fps_den,
    EBCancel *cancel, _Atomic uint64_t *progress_packets,
    EBClipExtractResult *out) {
    if (!ex || !ex->input.format || !out || end_tick <= target_kf_pts) {
        return AVERROR(EINVAL);
    }
    memset(out, 0, sizeof(*out));
    if (!eb_clip_extractor_can_copy(ex, NULL, 0)) {
        return EB_ERR_STREAM_COPY_UNSUPPORTED;
    }

    AVFormatContext *in_fmt = ex->input.format;
    AVStream *in_v = in_fmt->streams[ex->video_stream];
    AVStream *in_a = (ex->audio_stream >= 0) ? in_fmt->streams[ex->audio_stream] : NULL;

    EBOutput output = { .fd = -1 };
    AVFormatContext *out_fmt = NULL;
    AVBSFContext *audio_bsf = NULL;
    AVPacket *pkt = NULL;
    AVPacket *pre_audio[EB_PRE_IDR_AUDIO_CAP] = {0};
    int pre_audio_count = 0;
    int header_written = 0;
    int ret = 0;

    ret = eb_output_open(&output, output_fd, cancel, &out_fmt);
    if (ret < 0) goto cleanup;

    out_fmt->avoid_negative_ts = AVFMT_AVOID_NEG_TS_AUTO;

    AVStream *out_v = avformat_new_stream(out_fmt, NULL);
    if (!out_v) { ret = AVERROR(ENOMEM); goto cleanup; }
    ret = avcodec_parameters_copy(out_v->codecpar, in_v->codecpar);
    if (ret < 0) goto cleanup;
    if (out_v->codecpar->codec_id == AV_CODEC_ID_HEVC) {
        out_v->codecpar->codec_tag =
            (in_v->codecpar->codec_tag == MKTAG('h', 'v', 'c', '1')) ? MKTAG('h', 'v', 'c', '1') : 0;
    } else {
        out_v->codecpar->codec_tag = 0;
    }
    out_v->time_base = in_v->time_base;
    out_v->sample_aspect_ratio = in_v->sample_aspect_ratio;
    out_v->avg_frame_rate = in_v->avg_frame_rate;
    out_v->r_frame_rate = in_v->r_frame_rate;

    AVStream *out_a = NULL;
    if (in_a) {
        out_a = avformat_new_stream(out_fmt, NULL);
        if (!out_a) { ret = AVERROR(ENOMEM); goto cleanup; }
        if (in_a->codecpar->codec_id == AV_CODEC_ID_AAC &&
            (!in_a->codecpar->extradata || in_a->codecpar->extradata_size == 0)) {
            const AVBitStreamFilter *bsf = av_bsf_get_by_name("aac_adtstoasc");
            if (!bsf) { ret = EB_ERR_STREAM_COPY_UNSUPPORTED; goto cleanup; }
            ret = av_bsf_alloc(bsf, &audio_bsf);
            if (ret < 0) goto cleanup;
            ret = avcodec_parameters_copy(audio_bsf->par_in, in_a->codecpar);
            if (ret < 0) goto cleanup;
            audio_bsf->time_base_in = in_a->time_base;
            ret = av_bsf_init(audio_bsf);
            if (ret < 0) goto cleanup;
            ret = avcodec_parameters_copy(out_a->codecpar, audio_bsf->par_out);
            if (ret < 0) goto cleanup;
        } else {
            ret = avcodec_parameters_copy(out_a->codecpar, in_a->codecpar);
            if (ret < 0) goto cleanup;
        }
        out_a->codecpar->codec_tag = 0;
        out_a->time_base = in_a->time_base;
    }

    AVDictionary *mux_opts = NULL;
    av_dict_set(&mux_opts, "movflags", "+faststart+write_colr", 0);
    ret = avformat_write_header(out_fmt, &mux_opts);
    av_dict_free(&mux_opts);
    if (ret < 0) {
        if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
        goto cleanup;
    }
    header_written = 1;

    reset_input_streams(ex);
    ret = seek_input_backward(in_fmt, ex->video_stream, target_kf_pts);
    if (ret < 0) {
        ex->broken = 1;
        goto cleanup;
    }

    pkt = av_packet_alloc();
    if (!pkt) { ret = AVERROR(ENOMEM); goto cleanup; }

    int started = 0;
    int video_done = 0;
    int audio_done = (in_a == NULL) ? 1 : 0;
    int64_t origin_pts = AV_NOPTS_VALUE;
    int64_t audio_origin = AV_NOPTS_VALUE;
    int64_t audio_end = in_a ? av_rescale_q(end_tick, in_v->time_base, in_a->time_base) : 0;
    int64_t safety_margin = av_rescale_q(5, (AVRational){1, 1}, in_v->time_base);
    int64_t hard_end = (end_tick <= INT64_MAX - safety_margin) ? (end_tick + safety_margin) : INT64_MAX;
    int64_t last_v_dts = AV_NOPTS_VALUE;
    int64_t last_a_dts = AV_NOPTS_VALUE;
    int64_t max_v_end_pts = 0;
    int64_t nom_out_dur = av_rescale_q(
        nominal_frame_ticks > 0 ? nominal_frame_ticks : 1, in_v->time_base, out_v->time_base);
    if (nom_out_dur <= 0) nom_out_dur = 1;

    uint64_t seen_packets = 0;
    uint64_t video_frames = 0;
    uint64_t audio_packets = 0;

    while (!(video_done && audio_done)) {
        if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; goto cleanup; }
        if (seen_packets >= EB_MAX_COPY_PACKETS) { ret = AVERROR_INVALIDDATA; goto cleanup; }
        ret = av_read_frame(in_fmt, pkt);
        if (ret == AVERROR_EOF) {
            ret = 0;
            break;
        }
        if (ret < 0) {
            ex->broken = 1;
            goto cleanup;
        }
        seen_packets++;
        if (progress_packets && (seen_packets & 127) == 0) {
            atomic_store_explicit(progress_packets, seen_packets, memory_order_relaxed);
        }

        if (pkt->stream_index == ex->video_stream) {
            int64_t p_pts = (pkt->pts != AV_NOPTS_VALUE) ? pkt->pts : pkt->dts;
            int64_t p_dts = (pkt->dts != AV_NOPTS_VALUE) ? pkt->dts : p_pts;
            if (p_pts == AV_NOPTS_VALUE) {
                av_packet_unref(pkt);
                continue;
            }
            if (!started) {
                if ((pkt->flags & AV_PKT_FLAG_KEY) != 0 && p_pts >= target_kf_pts) {
                    if (p_pts >= end_tick) {
                        av_packet_unref(pkt);
                        ret = AVERROR(EINVAL);
                        goto cleanup;
                    }
                    started = 1;
                    origin_pts = p_pts;
                    if (in_a) {
                        audio_origin = av_rescale_q(origin_pts, in_v->time_base, in_a->time_base);
                    }
                } else {
                    if (p_dts >= hard_end) {
                        av_packet_unref(pkt);
                        break;
                    }
                    av_packet_unref(pkt);
                    continue;
                }
            } else {
                if (p_dts >= hard_end) {
                    av_packet_unref(pkt);
                    break;
                }
                if (video_done) {
                    av_packet_unref(pkt);
                    continue;
                }
                if (p_dts >= end_tick) {
                    video_done = 1;
                    av_packet_unref(pkt);
                    continue;
                }
                /* Drop open-GOP RASL frames with presentation timestamp before origin_pts. */
                if (p_pts < origin_pts) {
                    av_packet_unref(pkt);
                    continue;
                }
            }

            int64_t rel_pts = 0, rel_dts = 0;
            if (checked_sub_i64(p_pts, origin_pts, &rel_pts) < 0 ||
                checked_sub_i64(p_dts, origin_pts, &rel_dts) < 0) {
                av_packet_unref(pkt);
                ret = AVERROR(EINVAL);
                goto cleanup;
            }
            pkt->pts = rel_pts;
            pkt->dts = rel_dts;
            av_packet_rescale_ts(pkt, in_v->time_base, out_v->time_base);
            if (last_v_dts != AV_NOPTS_VALUE && pkt->dts <= last_v_dts) {
                pkt->dts = last_v_dts + 1;
                if (pkt->pts < pkt->dts) pkt->pts = pkt->dts;
            }
            last_v_dts = pkt->dts;
            int64_t pkt_dur = (pkt->duration > 0) ? pkt->duration : nom_out_dur;
            if (pkt->pts + pkt_dur > max_v_end_pts) {
                max_v_end_pts = pkt->pts + pkt_dur;
            }
            pkt->stream_index = out_v->index;
            pkt->pos = -1;
            ret = av_interleaved_write_frame(out_fmt, pkt);
            av_packet_unref(pkt);
            if (ret < 0) {
                if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
                goto cleanup;
            }
            video_frames++;

            /* Immediately after submitting the initial IDR, flush buffered pre-IDR audio. */
            if (video_frames == 1 && pre_audio_count > 0 && in_a && out_a) {
                for (int i = 0; i < pre_audio_count; i++) {
                    AVPacket *ap = pre_audio[i];
                    pre_audio[i] = NULL;
                    int64_t ap_pts = (ap->pts != AV_NOPTS_VALUE) ? ap->pts : ap->dts;
                    if (ap_pts != AV_NOPTS_VALUE && ap_pts >= audio_origin && ap_pts < audio_end) {
                        ret = write_audio_copy_pkt(out_fmt, in_a, out_a, audio_bsf, ap,
                            audio_origin, &last_a_dts, &audio_packets);
                        if (ret < 0) {
                            av_packet_free(&ap);
                            if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
                            goto cleanup;
                        }
                    }
                    av_packet_free(&ap);
                }
                pre_audio_count = 0;
            }
        } else if (in_a && out_a && pkt->stream_index == ex->audio_stream) {
            if (!started) {
                AVPacket *copy = av_packet_alloc();
                if (!copy) {
                    av_packet_unref(pkt);
                    ret = AVERROR(ENOMEM);
                    goto cleanup;
                }
                av_packet_move_ref(copy, pkt);
                if (pre_audio_count == EB_PRE_IDR_AUDIO_CAP) {
                    av_packet_free(&pre_audio[0]);
                    memmove(&pre_audio[0], &pre_audio[1],
                        (EB_PRE_IDR_AUDIO_CAP - 1) * sizeof(AVPacket *));
                    pre_audio[EB_PRE_IDR_AUDIO_CAP - 1] = copy;
                } else {
                    pre_audio[pre_audio_count++] = copy;
                }
            } else if (!audio_done) {
                int64_t ap_pts = (pkt->pts != AV_NOPTS_VALUE) ? pkt->pts : pkt->dts;
                if (ap_pts == AV_NOPTS_VALUE || ap_pts < audio_origin) {
                    av_packet_unref(pkt);
                    continue;
                }
                if (ap_pts >= audio_end) {
                    audio_done = 1;
                    av_packet_unref(pkt);
                    continue;
                }
                ret = write_audio_copy_pkt(out_fmt, in_a, out_a, audio_bsf, pkt,
                    audio_origin, &last_a_dts, &audio_packets);
                av_packet_unref(pkt);
                if (ret < 0) {
                    if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
                    goto cleanup;
                }
            } else {
                av_packet_unref(pkt);
            }
        } else {
            av_packet_unref(pkt);
        }
    }

    if (video_frames == 0 || origin_pts == AV_NOPTS_VALUE) {
        ret = AVERROR_EOF;
        goto cleanup;
    }

    ret = av_write_trailer(out_fmt);
    if (ret < 0) {
        if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
        goto cleanup;
    }
    if (progress_packets) {
        atomic_store_explicit(progress_packets, seen_packets, memory_order_relaxed);
    }

    if (max_v_end_pts <= 0) max_v_end_pts = nom_out_dur;
    int64_t src_dur = av_rescale_q(max_v_end_pts, out_v->time_base, in_v->time_base);
    if (src_dur <= 0) src_dur = nominal_frame_ticks > 0 ? nominal_frame_ticks : 1;

    out->actual_start_tick = origin_pts;
    out->actual_end_tick = origin_pts + src_dur;
    out->out_duration_ticks = max_v_end_pts;
    out->video_frames = video_frames;
    out->audio_packets = audio_packets;
    out->src_width = (uint32_t)in_v->codecpar->width;
    out->src_height = (uint32_t)in_v->codecpar->height;
    out->out_width = (uint32_t)out_v->codecpar->width;
    out->out_height = (uint32_t)out_v->codecpar->height;
    out->out_tb_num = out_v->time_base.num;
    out->out_tb_den = out_v->time_base.den;
    out->out_fps_num = fps_num;
    out->out_fps_den = fps_den;
    out->has_audio = (out_a != NULL) ? 1 : 0;
    out->padded_odd_dim = 0;
    out->actual_mode = 0;
    ret = 0;

cleanup:
    (void)header_written;
    for (int i = 0; i < pre_audio_count; i++) {
        av_packet_free(&pre_audio[i]);
    }
    av_packet_free(&pkt);
    av_bsf_free(&audio_bsf);
    eb_output_close(&output, &out_fmt);
    return ret;
}

/* ---------------- Frame-Accurate Re-Encode Extractor ---------------- */

static enum AVPixelFormat normalize_pix_fmt(enum AVPixelFormat fmt, int *is_jpeg_range) {
    switch (fmt) {
        case AV_PIX_FMT_YUVJ420P: *is_jpeg_range = 1; return AV_PIX_FMT_YUV420P;
        case AV_PIX_FMT_YUVJ422P: *is_jpeg_range = 1; return AV_PIX_FMT_YUV422P;
        case AV_PIX_FMT_YUVJ444P: *is_jpeg_range = 1; return AV_PIX_FMT_YUV444P;
        case AV_PIX_FMT_YUVJ440P: *is_jpeg_range = 1; return AV_PIX_FMT_YUV440P;
        default: return fmt;
    }
}

static int is_yuv_pix_fmt(enum AVPixelFormat fmt) {
    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(fmt);
    if (!desc) return 0;
    return (desc->flags & AV_PIX_FMT_FLAG_RGB) == 0 && desc->nb_components >= 3;
}

static int sws_cs_from_av(enum AVColorSpace spc) {
    switch (spc) {
        case AVCOL_SPC_BT470BG:
        case AVCOL_SPC_SMPTE170M: return SWS_CS_ITU601;
        case AVCOL_SPC_SMPTE240M: return SWS_CS_SMPTE240M;
        case AVCOL_SPC_BT2020_NCL:
        case AVCOL_SPC_BT2020_CL: return SWS_CS_BT2020;
        default: return SWS_CS_ITU709;
    }
}

typedef struct {
    struct SwsContext *sws;
    struct SwsContext *sws_444_to_420;
    AVFrame *tmp_444;
    enum AVPixelFormat last_fmt;
    int last_w;
    int last_h;
    int last_src_range;
    enum AVColorSpace last_spc;
    int src_w;
    int src_h;
    int enc_w;
    int enc_h;
    int padded;
    int dst_range;
    enum AVColorSpace dst_spc;
} EBVideoConverter;

static void eb_vconv_free(EBVideoConverter *c) {
    sws_freeContext(c->sws);
    sws_freeContext(c->sws_444_to_420);
    av_frame_free(&c->tmp_444);
    memset(c, 0, sizeof(*c));
}

static int eb_vconv_convert(EBVideoConverter *c, const AVFrame *src, AVFrame *dst) {
    int ret = av_frame_make_writable(dst);
    if (ret < 0) return ret;

    int jpeg_hint = 0;
    enum AVPixelFormat norm_fmt = normalize_pix_fmt((enum AVPixelFormat)src->format, &jpeg_hint);
    int src_range = (src->color_range == AVCOL_RANGE_JPEG || jpeg_hint) ? 1 : 0;
    enum AVColorSpace src_spc =
        (src->colorspace != AVCOL_SPC_UNSPECIFIED) ? src->colorspace : c->dst_spc;

    uint8_t black_y = c->dst_range ? 0 : 16;
    uint8_t black_uv = 128;

    /* Fast path: source is already YUV420P matching range & target src_w x src_h. */
    if (norm_fmt == AV_PIX_FMT_YUV420P &&
        src->width == c->src_w && src->height == c->src_h &&
        src_range == c->dst_range) {
        av_image_copy_plane(dst->data[0], dst->linesize[0],
            src->data[0], src->linesize[0], c->src_w, c->src_h);
        int cw_src = (c->src_w + 1) / 2;
        int ch_src = (c->src_h + 1) / 2;
        int cw_dst = c->enc_w / 2;
        int ch_dst = c->enc_h / 2;
        int copy_cw = cw_src < cw_dst ? cw_src : cw_dst;
        int copy_ch = ch_src < ch_dst ? ch_src : ch_dst;
        av_image_copy_plane(dst->data[1], dst->linesize[1],
            src->data[1], src->linesize[1], copy_cw, copy_ch);
        av_image_copy_plane(dst->data[2], dst->linesize[2],
            src->data[2], src->linesize[2], copy_cw, copy_ch);
        if (c->padded) {
            if (c->enc_w > c->src_w) {
                for (int y = 0; y < c->src_h; y++) {
                    dst->data[0][y * dst->linesize[0] + c->src_w] = black_y;
                }
            }
            if (c->enc_h > c->src_h) {
                memset(dst->data[0] + c->src_h * dst->linesize[0], black_y, (size_t)c->enc_w);
            }
        }
        return 0;
    }

    int need_reinit = (!c->sws || c->last_fmt != norm_fmt ||
        c->last_w != src->width || c->last_h != src->height ||
        c->last_src_range != src_range || c->last_spc != src_spc);

    if (!c->padded) {
        if (need_reinit) {
            sws_freeContext(c->sws);
            c->sws = sws_getContext(src->width, src->height, norm_fmt,
                c->enc_w, c->enc_h, AV_PIX_FMT_YUV420P, SWS_BILINEAR, NULL, NULL, NULL);
            if (!c->sws) return AVERROR(ENOMEM);
            if (is_yuv_pix_fmt(norm_fmt)) {
                const int *inv_tbl = sws_getCoefficients(sws_cs_from_av(src_spc));
                const int *tbl = sws_getCoefficients(sws_cs_from_av(c->dst_spc));
                sws_setColorspaceDetails(c->sws, inv_tbl, src_range, tbl, c->dst_range,
                    0, 1 << 16, 1 << 16);
            }
            c->last_fmt = norm_fmt;
            c->last_w = src->width;
            c->last_h = src->height;
            c->last_src_range = src_range;
            c->last_spc = src_spc;
        }
        sws_scale(c->sws, (const uint8_t *const *)src->data, src->linesize,
            0, src->height, dst->data, dst->linesize);
        return 0;
    }

    /* Padded odd-dimension conversion for non-YUV420P or range-converting inputs:
       scale to src_w x src_h in YUV444P, pad 1px edges with YUV-correct black,
       then convert enc_w x enc_h YUV444P -> YUV420P cleanly. */
    if (!c->tmp_444) {
        c->tmp_444 = av_frame_alloc();
        if (!c->tmp_444) return AVERROR(ENOMEM);
        c->tmp_444->format = AV_PIX_FMT_YUV444P;
        c->tmp_444->width = c->enc_w;
        c->tmp_444->height = c->enc_h;
        ret = av_frame_get_buffer(c->tmp_444, 32);
        if (ret < 0) return ret;
    }
    if (need_reinit) {
        sws_freeContext(c->sws);
        c->sws = sws_getContext(src->width, src->height, norm_fmt,
            c->src_w, c->src_h, AV_PIX_FMT_YUV444P, SWS_BILINEAR, NULL, NULL, NULL);
        if (!c->sws) return AVERROR(ENOMEM);
        if (is_yuv_pix_fmt(norm_fmt)) {
            const int *inv_tbl = sws_getCoefficients(sws_cs_from_av(src_spc));
            const int *tbl = sws_getCoefficients(sws_cs_from_av(c->dst_spc));
            sws_setColorspaceDetails(c->sws, inv_tbl, src_range, tbl, c->dst_range,
                0, 1 << 16, 1 << 16);
        }
        if (!c->sws_444_to_420) {
            c->sws_444_to_420 = sws_getContext(c->enc_w, c->enc_h, AV_PIX_FMT_YUV444P,
                c->enc_w, c->enc_h, AV_PIX_FMT_YUV420P, SWS_BILINEAR, NULL, NULL, NULL);
            if (!c->sws_444_to_420) return AVERROR(ENOMEM);
        }
        c->last_fmt = norm_fmt;
        c->last_w = src->width;
        c->last_h = src->height;
        c->last_src_range = src_range;
        c->last_spc = src_spc;
    }

    sws_scale(c->sws, (const uint8_t *const *)src->data, src->linesize,
        0, src->height, c->tmp_444->data, c->tmp_444->linesize);

    if (c->enc_w > c->src_w) {
        for (int y = 0; y < c->src_h; y++) {
            c->tmp_444->data[0][y * c->tmp_444->linesize[0] + c->src_w] = black_y;
            c->tmp_444->data[1][y * c->tmp_444->linesize[1] + c->src_w] = black_uv;
            c->tmp_444->data[2][y * c->tmp_444->linesize[2] + c->src_w] = black_uv;
        }
    }
    if (c->enc_h > c->src_h) {
        memset(c->tmp_444->data[0] + c->src_h * c->tmp_444->linesize[0], black_y, (size_t)c->enc_w);
        memset(c->tmp_444->data[1] + c->src_h * c->tmp_444->linesize[1], black_uv, (size_t)c->enc_w);
        memset(c->tmp_444->data[2] + c->src_h * c->tmp_444->linesize[2], black_uv, (size_t)c->enc_w);
    }

    sws_scale(c->sws_444_to_420, (const uint8_t *const *)c->tmp_444->data, c->tmp_444->linesize,
        0, c->enc_h, dst->data, dst->linesize);
    return 0;
}

static int drain_video_encoder(
    AVCodecContext *v_enc, AVFormatContext *out_fmt, AVStream *out_v,
    AVPacket *enc_pkt, uint64_t *video_frames, int64_t *max_v_end_pts, int64_t nom_out_dur,
    EBOutput *output) {
    for (;;) {
        int ret = avcodec_receive_packet(v_enc, enc_pkt);
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) return 0;
        if (ret < 0) return ret;
        av_packet_rescale_ts(enc_pkt, v_enc->time_base, out_v->time_base);
        int64_t dur = (enc_pkt->duration > 0) ? enc_pkt->duration : nom_out_dur;
        if (enc_pkt->pts != AV_NOPTS_VALUE && enc_pkt->pts + dur > *max_v_end_pts) {
            *max_v_end_pts = enc_pkt->pts + dur;
        }
        enc_pkt->stream_index = out_v->index;
        enc_pkt->pos = -1;
        ret = av_interleaved_write_frame(out_fmt, enc_pkt);
        av_packet_unref(enc_pkt);
        if (ret < 0) {
            if (output->last_errno != 0) return map_output_errno(output->last_errno);
            return ret;
        }
        (*video_frames)++;
    }
}

static int encode_one_video_frame(
    EBVideoConverter *vconv, const AVFrame *src, AVFrame *enc_frame,
    int64_t enc_pts, AVCodecContext *v_enc, AVFormatContext *out_fmt, AVStream *out_v,
    AVPacket *enc_pkt, uint64_t *video_frames, int64_t *max_v_end_pts, int64_t nom_out_dur,
    EBOutput *output) {
    int ret = eb_vconv_convert(vconv, src, enc_frame);
    if (ret < 0) return ret;
    enc_frame->pts = enc_pts;
    enc_frame->pict_type = AV_PICTURE_TYPE_NONE;
    ret = avcodec_send_frame(v_enc, enc_frame);
    if (ret < 0) return ret;
    return drain_video_encoder(v_enc, out_fmt, out_v, enc_pkt, video_frames,
        max_v_end_pts, nom_out_dur, output);
}

static int drain_audio_encoder(
    AVCodecContext *a_enc, AVFormatContext *out_fmt, AVStream *out_a,
    AVPacket *enc_pkt, int64_t clip_dur_48k, uint64_t *audio_packets, EBOutput *output) {
    for (;;) {
        int ret = avcodec_receive_packet(a_enc, enc_pkt);
        if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) return 0;
        if (ret < 0) return ret;
        if (enc_pkt->pts != AV_NOPTS_VALUE && enc_pkt->pts >= clip_dur_48k) {
            av_packet_unref(enc_pkt);
            continue;
        }
        if (enc_pkt->pts != AV_NOPTS_VALUE && enc_pkt->duration > 0 &&
            enc_pkt->pts + enc_pkt->duration > clip_dur_48k) {
            enc_pkt->duration = clip_dur_48k - enc_pkt->pts;
        }
        av_packet_rescale_ts(enc_pkt, a_enc->time_base, out_a->time_base);
        enc_pkt->stream_index = out_a->index;
        enc_pkt->pos = -1;
        ret = av_interleaved_write_frame(out_fmt, enc_pkt);
        av_packet_unref(enc_pkt);
        if (ret < 0) {
            if (output->last_errno != 0) return map_output_errno(output->last_errno);
            return ret;
        }
        (*audio_packets)++;
    }
}

static int pump_audio_fifo(
    AVAudioFifo *fifo, AVCodecContext *a_enc, AVFrame *a_enc_frame,
    AVFormatContext *out_fmt, AVStream *out_a, AVPacket *enc_pkt,
    int64_t *aac_pts, int64_t clip_dur_48k, int flush_partial,
    uint64_t *audio_packets, EBOutput *output) {
    int frame_size = a_enc->frame_size > 0 ? a_enc->frame_size : 1024;
    while (av_audio_fifo_size(fifo) >= frame_size ||
           (flush_partial && av_audio_fifo_size(fifo) > 0)) {
        int avail = av_audio_fifo_size(fifo);
        int take = (avail >= frame_size) ? frame_size : avail;
        a_enc_frame->nb_samples = take;
        int ret = av_frame_make_writable(a_enc_frame);
        if (ret < 0) return ret;
        int got = av_audio_fifo_read(fifo, (void **)a_enc_frame->data, take);
        if (got < take) return AVERROR(EIO);
        a_enc_frame->pts = *aac_pts;
        *aac_pts += take;
        ret = avcodec_send_frame(a_enc, a_enc_frame);
        if (ret < 0) return ret;
        ret = drain_audio_encoder(a_enc, out_fmt, out_a, enc_pkt, clip_dur_48k,
            audio_packets, output);
        if (ret < 0) return ret;
    }
    return 0;
}

static int push_silence_samples(
    AVAudioFifo *fifo, int channels, int64_t count,
    AVCodecContext *a_enc, AVFrame *a_enc_frame, AVFormatContext *out_fmt, AVStream *out_a,
    AVPacket *enc_pkt, int64_t *aac_pts, int64_t clip_dur_48k,
    uint64_t *audio_packets, EBOutput *output) {
    static const float zeros[1024] = {0};
    void *ptrs[2] = { (void *)zeros, (void *)zeros };
    if (channels > 2) return AVERROR(EINVAL);
    while (count > 0) {
        int chunk = (count > 1024) ? 1024 : (int)count;
        if (av_audio_fifo_size(fifo) + chunk > EB_MAX_FIFO_SAMPLES) {
            int ret = pump_audio_fifo(fifo, a_enc, a_enc_frame, out_fmt, out_a, enc_pkt,
                aac_pts, clip_dur_48k, 0, audio_packets, output);
            if (ret < 0) return ret;
        }
        int wrote = av_audio_fifo_write(fifo, ptrs, chunk);
        if (wrote < chunk) return AVERROR(ENOMEM);
        count -= chunk;
    }
    return pump_audio_fifo(fifo, a_enc, a_enc_frame, out_fmt, out_a, enc_pkt,
        aac_pts, clip_dur_48k, 0, audio_packets, output);
}

static int feed_resampled_samples(
    uint8_t **buf, int out_nb, int64_t pts_48k, int64_t start_48k, int64_t clip_dur_48k,
    int out_channels, int64_t *next_out_sample, int *audio_done,
    AVAudioFifo *fifo, AVCodecContext *a_enc, AVFrame *a_enc_frame,
    AVFormatContext *out_fmt, AVStream *out_a, AVPacket *enc_pkt,
    int64_t *aac_pts, uint64_t *audio_packets, EBOutput *output) {
    if (out_nb <= 0 || *audio_done) return 0;
    int64_t end_48k = start_48k + clip_dur_48k;
    if (pts_48k + out_nb <= start_48k) return 0;
    if (pts_48k >= end_48k) {
        *audio_done = 1;
        return 0;
    }
    int64_t skip_in = (pts_48k < start_48k) ? (start_48k - pts_48k) : 0;
    int64_t rel_start = (pts_48k + skip_in) - start_48k;
    if (rel_start > *next_out_sample) {
        int64_t gap = rel_start - *next_out_sample;
        if (*next_out_sample + gap > clip_dur_48k) {
            gap = clip_dur_48k - *next_out_sample;
        }
        if (gap > 0) {
            int ret = push_silence_samples(fifo, out_channels, gap, a_enc, a_enc_frame,
                out_fmt, out_a, enc_pkt, aac_pts, clip_dur_48k, audio_packets, output);
            if (ret < 0) return ret;
            *next_out_sample += gap;
        }
    }
    if (*next_out_sample >= clip_dur_48k) {
        *audio_done = 1;
        return 0;
    }
    int64_t extra_skip = 0;
    if (rel_start < *next_out_sample) {
        extra_skip = *next_out_sample - rel_start;
    }
    int64_t total_skip = skip_in + extra_skip;
    if (total_skip >= out_nb) return 0;
    int64_t avail = (int64_t)out_nb - total_skip;
    int64_t rem = clip_dur_48k - *next_out_sample;
    int take = (int)(avail < rem ? avail : rem);
    if (take <= 0) return 0;

    void *slice_ptrs[2] = { NULL, NULL };
    for (int ch = 0; ch < out_channels; ch++) {
        slice_ptrs[ch] = buf[ch] + (size_t)total_skip * sizeof(float);
    }
    if (av_audio_fifo_size(fifo) + take > EB_MAX_FIFO_SAMPLES) {
        int ret = pump_audio_fifo(fifo, a_enc, a_enc_frame, out_fmt, out_a, enc_pkt,
            aac_pts, clip_dur_48k, 0, audio_packets, output);
        if (ret < 0) return ret;
    }
    if (av_audio_fifo_size(fifo) + take > EB_MAX_FIFO_SAMPLES) {
        return AVERROR(ENOMEM);
    }
    int wrote = av_audio_fifo_write(fifo, slice_ptrs, take);
    if (wrote < take) return AVERROR(ENOMEM);
    *next_out_sample += take;
    if (*next_out_sample >= clip_dur_48k) {
        *audio_done = 1;
    }
    return pump_audio_fifo(fifo, a_enc, a_enc_frame, out_fmt, out_a, enc_pkt,
        aac_pts, clip_dur_48k, 0, audio_packets, output);
}

int eb_clip_extract_accurate(
    EBClipExtractor *ex, int output_fd,
    int64_t start_tick, int64_t end_tick, int64_t target_kf_pts, int64_t first_pts,
    int64_t nominal_frame_ticks, int32_t fps_num, int32_t fps_den,
    EBCancel *cancel, _Atomic uint64_t *progress_packets,
    EBClipExtractResult *out) {
    if (!ex || !ex->input.format || !out || end_tick <= start_tick || fps_num <= 0 || fps_den <= 0) {
        return AVERROR(EINVAL);
    }
    memset(out, 0, sizeof(*out));

    AVFormatContext *in_fmt = ex->input.format;
    AVStream *in_v = in_fmt->streams[ex->video_stream];
    AVStream *in_a = (ex->audio_stream >= 0) ? in_fmt->streams[ex->audio_stream] : NULL;

    int src_w = in_v->codecpar->width;
    int src_h = in_v->codecpar->height;
    if (src_w < 1 || src_h < 1 || src_w > EB_MAX_DIM || src_h > EB_MAX_DIM ||
        (int64_t)src_w * (int64_t)src_h > EB_MAX_PIXELS) {
        return AVERROR(EINVAL);
    }
    int enc_w = (src_w & 1) ? (src_w + 1) : src_w;
    int enc_h = (src_h & 1) ? (src_h + 1) : src_h;
    int padded = (enc_w != src_w || enc_h != src_h) ? 1 : 0;

    EBOutput output = { .fd = -1 };
    AVFormatContext *out_fmt = NULL;
    AVCodecContext *v_dec = NULL;
    AVCodecContext *v_enc = NULL;
    AVCodecContext *a_dec = NULL;
    AVCodecContext *a_enc = NULL;
    SwrContext *swr = NULL;
    AVAudioFifo *fifo = NULL;
    AVPacket *pkt = NULL;
    AVPacket *enc_pkt = NULL;
    AVFrame *dec_v_frame = NULL;
    AVFrame *covering_frame = NULL;
    AVFrame *enc_v_frame = NULL;
    AVFrame *dec_a_frame = NULL;
    AVFrame *enc_a_frame = NULL;
    uint8_t **swr_buf = NULL;
    int swr_buf_samples = 0;
    EBVideoConverter vconv = {0};
    int ret = 0;

    /* Video decoder */
    const AVCodec *vd = avcodec_find_decoder(in_v->codecpar->codec_id);
    if (!vd) { ret = AVERROR_DECODER_NOT_FOUND; goto cleanup; }
    v_dec = avcodec_alloc_context3(vd);
    if (!v_dec) { ret = AVERROR(ENOMEM); goto cleanup; }
    ret = avcodec_parameters_to_context(v_dec, in_v->codecpar);
    if (ret < 0) goto cleanup;
    v_dec->thread_count = 2;
    v_dec->thread_type = FF_THREAD_SLICE;
    v_dec->max_pixels = EB_MAX_PIXELS;
    v_dec->pkt_timebase = in_v->time_base;
    ret = avcodec_open2(v_dec, vd, NULL);
    if (ret < 0) goto cleanup;

    /* Output MP4 context */
    ret = eb_output_open(&output, output_fd, cancel, &out_fmt);
    if (ret < 0) goto cleanup;
    out_fmt->avoid_negative_ts = AVFMT_AVOID_NEG_TS_AUTO;

    /* Video encoder (libx264, veryfast, crf 18) */
    const AVCodec *ve = avcodec_find_encoder_by_name("libx264");
    if (!ve) ve = avcodec_find_encoder(AV_CODEC_ID_H264);
    if (!ve) { ret = AVERROR_ENCODER_NOT_FOUND; goto cleanup; }
    v_enc = avcodec_alloc_context3(ve);
    if (!v_enc) { ret = AVERROR(ENOMEM); goto cleanup; }

    AVRational eff_fps = { fps_num, fps_den };
    AVRational enc_tb = (in_v->time_base.num > 0 && in_v->time_base.den > 0 &&
                         in_v->time_base.den <= 90000)
        ? in_v->time_base
        : (AVRational){ 1, 90000 };

    int jpeg_hint = 0;
    (void)normalize_pix_fmt((enum AVPixelFormat)in_v->codecpar->format, &jpeg_hint);
    enum AVColorRange dst_range =
        (in_v->codecpar->color_range == AVCOL_RANGE_JPEG || jpeg_hint)
            ? AVCOL_RANGE_JPEG
            : AVCOL_RANGE_MPEG;
    enum AVColorSpace dst_spc =
        (in_v->codecpar->color_space != AVCOL_SPC_UNSPECIFIED &&
         in_v->codecpar->color_space != AVCOL_SPC_RGB)
            ? in_v->codecpar->color_space
            : AVCOL_SPC_BT709;
    enum AVColorPrimaries dst_pri =
        (in_v->codecpar->color_primaries != AVCOL_PRI_UNSPECIFIED)
            ? in_v->codecpar->color_primaries
            : AVCOL_PRI_BT709;
    enum AVColorTransferCharacteristic dst_trc =
        (in_v->codecpar->color_trc != AVCOL_TRC_UNSPECIFIED)
            ? in_v->codecpar->color_trc
            : AVCOL_TRC_BT709;

    v_enc->width = enc_w;
    v_enc->height = enc_h;
    v_enc->pix_fmt = AV_PIX_FMT_YUV420P;
    v_enc->time_base = enc_tb;
    v_enc->framerate = eff_fps;
    int gop = (int)((int64_t)fps_num * 2 / fps_den);
    if (gop < 24) gop = 24;
    if (gop > 120) gop = 120;
    v_enc->gop_size = gop;
    v_enc->max_b_frames = 2;
    v_enc->thread_count = 2;
    v_enc->color_range = dst_range;
    v_enc->colorspace = dst_spc;
    v_enc->color_primaries = dst_pri;
    v_enc->color_trc = dst_trc;
    if (out_fmt->oformat->flags & AVFMT_GLOBALHEADER) {
        v_enc->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    }
    av_opt_set(v_enc->priv_data, "preset", "veryfast", 0);
    av_opt_set(v_enc->priv_data, "crf", "18", 0);
    ret = avcodec_open2(v_enc, ve, NULL);
    if (ret < 0) goto cleanup;

    AVStream *out_v = avformat_new_stream(out_fmt, NULL);
    if (!out_v) { ret = AVERROR(ENOMEM); goto cleanup; }
    ret = avcodec_parameters_from_context(out_v->codecpar, v_enc);
    if (ret < 0) goto cleanup;
    ret = copy_display_matrix(out_v->codecpar, in_v->codecpar);
    if (ret < 0) goto cleanup;
    out_v->time_base = enc_tb;
    out_v->avg_frame_rate = eff_fps;
    out_v->r_frame_rate = eff_fps;
    out_v->sample_aspect_ratio = in_v->sample_aspect_ratio;

    /* Optional audio decoder + resampler + AAC encoder */
    AVStream *out_a = NULL;
    int out_channels = 0;
    if (in_a) {
        int nb_ch = in_a->codecpar->ch_layout.nb_channels;
        int sr = in_a->codecpar->sample_rate;
        if (nb_ch < 1 || nb_ch > EB_MAX_AUDIO_CHANNELS || sr < 1 || sr > EB_MAX_AUDIO_RATE) {
            ret = AVERROR(EINVAL);
            goto cleanup;
        }
        const AVCodec *ad = avcodec_find_decoder(in_a->codecpar->codec_id);
        if (!ad) { ret = AVERROR_DECODER_NOT_FOUND; goto cleanup; }
        a_dec = avcodec_alloc_context3(ad);
        if (!a_dec) { ret = AVERROR(ENOMEM); goto cleanup; }
        ret = avcodec_parameters_to_context(a_dec, in_a->codecpar);
        if (ret < 0) goto cleanup;
        a_dec->pkt_timebase = in_a->time_base;
        ret = avcodec_open2(a_dec, ad, NULL);
        if (ret < 0) goto cleanup;

        const AVCodec *ae = avcodec_find_encoder(AV_CODEC_ID_AAC);
        if (!ae) { ret = AVERROR_ENCODER_NOT_FOUND; goto cleanup; }
        a_enc = avcodec_alloc_context3(ae);
        if (!a_enc) { ret = AVERROR(ENOMEM); goto cleanup; }
        out_channels = (nb_ch == 1) ? 1 : 2;
        av_channel_layout_default(&a_enc->ch_layout, out_channels);
        a_enc->sample_rate = 48000;
        a_enc->sample_fmt = AV_SAMPLE_FMT_FLTP;
        a_enc->bit_rate = (out_channels == 1) ? 192000 : 320000;
        a_enc->time_base = (AVRational){ 1, 48000 };
        if (out_fmt->oformat->flags & AVFMT_GLOBALHEADER) {
            a_enc->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
        }
        ret = avcodec_open2(a_enc, ae, NULL);
        if (ret < 0) goto cleanup;

        out_a = avformat_new_stream(out_fmt, NULL);
        if (!out_a) { ret = AVERROR(ENOMEM); goto cleanup; }
        ret = avcodec_parameters_from_context(out_a->codecpar, a_enc);
        if (ret < 0) goto cleanup;
        out_a->time_base = a_enc->time_base;

        AVChannelLayout in_layout = {0};
        if (a_dec->ch_layout.order == AV_CHANNEL_ORDER_UNSPEC) {
            av_channel_layout_default(&in_layout, nb_ch);
        } else {
            ret = av_channel_layout_copy(&in_layout, &a_dec->ch_layout);
            if (ret < 0) goto cleanup;
        }
        ret = swr_alloc_set_opts2(&swr,
            &a_enc->ch_layout, AV_SAMPLE_FMT_FLTP, 48000,
            &in_layout, a_dec->sample_fmt, a_dec->sample_rate,
            0, NULL);
        av_channel_layout_uninit(&in_layout);
        if (ret < 0 || !swr) goto cleanup;
        ret = swr_init(swr);
        if (ret < 0) goto cleanup;

        fifo = av_audio_fifo_alloc(AV_SAMPLE_FMT_FLTP, out_channels, 8192);
        if (!fifo) { ret = AVERROR(ENOMEM); goto cleanup; }

        dec_a_frame = av_frame_alloc();
        enc_a_frame = av_frame_alloc();
        if (!dec_a_frame || !enc_a_frame) { ret = AVERROR(ENOMEM); goto cleanup; }
        enc_a_frame->format = AV_SAMPLE_FMT_FLTP;
        enc_a_frame->sample_rate = 48000;
        enc_a_frame->nb_samples = a_enc->frame_size > 0 ? a_enc->frame_size : 1024;
        ret = av_channel_layout_copy(&enc_a_frame->ch_layout, &a_enc->ch_layout);
        if (ret < 0) goto cleanup;
        ret = av_frame_get_buffer(enc_a_frame, 0);
        if (ret < 0) goto cleanup;
    }

    AVDictionary *mux_opts = NULL;
    av_dict_set(&mux_opts, "movflags", "+faststart+write_colr", 0);
    ret = avformat_write_header(out_fmt, &mux_opts);
    av_dict_free(&mux_opts);
    if (ret < 0) {
        if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
        goto cleanup;
    }

    /* Prepare frames & converter */
    pkt = av_packet_alloc();
    enc_pkt = av_packet_alloc();
    dec_v_frame = av_frame_alloc();
    covering_frame = av_frame_alloc();
    enc_v_frame = av_frame_alloc();
    if (!pkt || !enc_pkt || !dec_v_frame || !covering_frame || !enc_v_frame) {
        ret = AVERROR(ENOMEM);
        goto cleanup;
    }
    enc_v_frame->format = AV_PIX_FMT_YUV420P;
    enc_v_frame->width = enc_w;
    enc_v_frame->height = enc_h;
    enc_v_frame->color_range = dst_range;
    enc_v_frame->colorspace = dst_spc;
    enc_v_frame->color_primaries = dst_pri;
    enc_v_frame->color_trc = dst_trc;
    ret = av_frame_get_buffer(enc_v_frame, 32);
    if (ret < 0) goto cleanup;

    vconv.src_w = src_w;
    vconv.src_h = src_h;
    vconv.enc_w = enc_w;
    vconv.enc_h = enc_h;
    vconv.padded = padded;
    vconv.dst_range = (dst_range == AVCOL_RANGE_JPEG) ? 1 : 0;
    vconv.dst_spc = dst_spc;

    /* Seek to min(target_kf_pts, start_tick - 150ms), clamped >= first_pts */
    int64_t preroll = av_rescale_q(150, (AVRational){ 1, 1000 }, in_v->time_base);
    int64_t preroll_ts = (start_tick >= INT64_MIN + preroll) ? (start_tick - preroll) : INT64_MIN;
    int64_t seek_ts = (preroll_ts < target_kf_pts) ? preroll_ts : target_kf_pts;
    if (seek_ts < first_pts) seek_ts = first_pts;

    reset_input_streams(ex);
    ret = seek_input_backward(in_fmt, ex->video_stream, seek_ts);
    if (ret < 0) {
        ex->broken = 1;
        goto cleanup;
    }

    int has_covering = 0;
    int video_started = 0;
    int video_done = 0;
    int audio_done = (in_a == NULL) ? 1 : 0;
    int64_t last_enc_pts = -1;
    int64_t max_v_end_pts = 0;
    int64_t nom_out_dur = av_rescale_q(
        nominal_frame_ticks > 0 ? nominal_frame_ticks : 1, in_v->time_base, out_v->time_base);
    if (nom_out_dur <= 0) nom_out_dur = 1;

    int64_t start_48k = av_rescale_q(start_tick, in_v->time_base, (AVRational){ 1, 48000 });
    int64_t clip_dur_48k = av_rescale_q_rnd(
        end_tick - start_tick, in_v->time_base, (AVRational){ 1, 48000 }, AV_ROUND_NEAR_INF);
    if (clip_dur_48k < 0) clip_dur_48k = 0;
    int64_t next_out_sample = 0;
    int64_t aac_pts = 0;
    int64_t running_a_48k = start_48k;
    int running_a_init = 0;

    uint64_t seen_packets = 0;
    uint64_t video_frames = 0;
    uint64_t audio_packets = 0;

    int64_t safety_margin = av_rescale_q(5, (AVRational){ 1, 1 }, in_v->time_base);
    int64_t hard_end = (end_tick <= INT64_MAX - safety_margin) ? (end_tick + safety_margin) : INT64_MAX;

    while (!(video_done && audio_done)) {
        if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; goto cleanup; }
        ret = av_read_frame(in_fmt, pkt);
        if (ret == AVERROR_EOF) {
            ret = 0;
            break;
        }
        if (ret < 0) {
            ex->broken = 1;
            goto cleanup;
        }
        seen_packets++;
        if (progress_packets && (seen_packets & 63) == 0) {
            atomic_store_explicit(progress_packets, seen_packets, memory_order_relaxed);
        }

        if (pkt->stream_index == ex->video_stream) {
            int64_t p_dts = (pkt->dts != AV_NOPTS_VALUE) ? pkt->dts : pkt->pts;
            if (p_dts != AV_NOPTS_VALUE && p_dts >= hard_end) {
                video_done = 1;
                av_packet_unref(pkt);
                break;
            }
            if (video_done) {
                av_packet_unref(pkt);
                continue;
            }
            ret = avcodec_send_packet(v_dec, pkt);
            av_packet_unref(pkt);
            if (ret < 0 && ret != AVERROR(EAGAIN)) {
                /* Skip corrupt packet if non-fatal, else abort */
                if (ret == AVERROR_INVALIDDATA) continue;
                goto cleanup;
            }
            for (;;) {
                if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; goto cleanup; }
                ret = avcodec_receive_frame(v_dec, dec_v_frame);
                if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
                    ret = 0;
                    break;
                }
                if (ret < 0) goto cleanup;

                int64_t f_pts = dec_v_frame->best_effort_timestamp;
                if (f_pts == AV_NOPTS_VALUE) f_pts = dec_v_frame->pts;
                if (f_pts == AV_NOPTS_VALUE) {
                    av_frame_unref(dec_v_frame);
                    continue;
                }

                if (!video_started) {
                    if (f_pts < start_tick) {
                        av_frame_unref(covering_frame);
                        av_frame_move_ref(covering_frame, dec_v_frame);
                        has_covering = 1;
                    } else if (f_pts == start_tick) {
                        av_frame_unref(covering_frame);
                        has_covering = 0;
                        video_started = 1;
                        last_enc_pts = 0;
                        ret = encode_one_video_frame(&vconv, dec_v_frame, enc_v_frame, 0,
                            v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                            nom_out_dur, &output);
                        av_frame_unref(dec_v_frame);
                        if (ret < 0) goto cleanup;
                    } else {
                        /* f_pts > start_tick */
                        video_started = 1;
                        if (has_covering) {
                            last_enc_pts = 0;
                            ret = encode_one_video_frame(&vconv, covering_frame, enc_v_frame, 0,
                                v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                                nom_out_dur, &output);
                            av_frame_unref(covering_frame);
                            has_covering = 0;
                            if (ret < 0) { av_frame_unref(dec_v_frame); goto cleanup; }
                        }
                        if (f_pts >= end_tick) {
                            video_done = 1;
                            av_frame_unref(dec_v_frame);
                            break;
                        }
                        int64_t enc_pts = av_rescale_q(f_pts - start_tick, in_v->time_base, enc_tb);
                        if (last_enc_pts >= 0 && enc_pts <= last_enc_pts) enc_pts = last_enc_pts + 1;
                        if (enc_pts < 0) enc_pts = 0;
                        last_enc_pts = enc_pts;
                        ret = encode_one_video_frame(&vconv, dec_v_frame, enc_v_frame, enc_pts,
                            v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                            nom_out_dur, &output);
                        av_frame_unref(dec_v_frame);
                        if (ret < 0) goto cleanup;
                    }
                } else {
                    if (f_pts >= end_tick) {
                        video_done = 1;
                        av_frame_unref(dec_v_frame);
                        break;
                    }
                    int64_t enc_pts = av_rescale_q(f_pts - start_tick, in_v->time_base, enc_tb);
                    if (enc_pts <= last_enc_pts) enc_pts = last_enc_pts + 1;
                    last_enc_pts = enc_pts;
                    ret = encode_one_video_frame(&vconv, dec_v_frame, enc_v_frame, enc_pts,
                        v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                        nom_out_dur, &output);
                    av_frame_unref(dec_v_frame);
                    if (ret < 0) goto cleanup;
                }
            }
        } else if (in_a && out_a && pkt->stream_index == ex->audio_stream && !audio_done) {
            ret = avcodec_send_packet(a_dec, pkt);
            av_packet_unref(pkt);
            if (ret < 0 && ret != AVERROR(EAGAIN)) {
                if (ret == AVERROR_INVALIDDATA) continue;
                goto cleanup;
            }
            for (;;) {
                if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; goto cleanup; }
                ret = avcodec_receive_frame(a_dec, dec_a_frame);
                if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
                    ret = 0;
                    break;
                }
                if (ret < 0) goto cleanup;

                int64_t delay_48k = swr_get_delay(swr, 48000);
                int64_t frame_pts_48k = running_a_48k;
                int64_t a_ts = dec_a_frame->best_effort_timestamp;
                if (a_ts == AV_NOPTS_VALUE) a_ts = dec_a_frame->pts;
                if (a_ts != AV_NOPTS_VALUE) {
                    frame_pts_48k = av_rescale_q(a_ts, in_a->time_base, (AVRational){ 1, 48000 }) - delay_48k;
                    running_a_init = 1;
                } else if (!running_a_init) {
                    running_a_init = 1;
                }

                int max_out = (int)av_rescale_rnd(
                    swr_get_delay(swr, a_dec->sample_rate) + dec_a_frame->nb_samples,
                    48000, a_dec->sample_rate, AV_ROUND_UP) + 64;
                if (max_out > swr_buf_samples) {
                    if (swr_buf) { av_freep(&swr_buf[0]); av_freep(&swr_buf); }
                    ret = av_samples_alloc_array_and_samples(&swr_buf, NULL, out_channels,
                        max_out, AV_SAMPLE_FMT_FLTP, 0);
                    if (ret < 0) { av_frame_unref(dec_a_frame); goto cleanup; }
                    swr_buf_samples = max_out;
                }
                int out_nb = swr_convert(swr, swr_buf, max_out,
                    (const uint8_t **)dec_a_frame->extended_data, dec_a_frame->nb_samples);
                av_frame_unref(dec_a_frame);
                if (out_nb < 0) { ret = out_nb; goto cleanup; }
                running_a_48k = frame_pts_48k + out_nb;

                ret = feed_resampled_samples(swr_buf, out_nb, frame_pts_48k, start_48k, clip_dur_48k,
                    out_channels, &next_out_sample, &audio_done, fifo, a_enc, enc_a_frame,
                    out_fmt, out_a, enc_pkt, &aac_pts, &audio_packets, &output);
                if (ret < 0) goto cleanup;
                if (audio_done) break;
            }
        } else {
            av_packet_unref(pkt);
        }
    }

    /* Flush video decoder */
    if (!video_done) {
        avcodec_send_packet(v_dec, NULL);
        for (;;) {
            if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; goto cleanup; }
            ret = avcodec_receive_frame(v_dec, dec_v_frame);
            if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) { ret = 0; break; }
            if (ret < 0) goto cleanup;
            int64_t f_pts = dec_v_frame->best_effort_timestamp;
            if (f_pts == AV_NOPTS_VALUE) f_pts = dec_v_frame->pts;
            if (f_pts == AV_NOPTS_VALUE) { av_frame_unref(dec_v_frame); continue; }
            if (!video_started) {
                if (f_pts < start_tick) {
                    av_frame_unref(covering_frame);
                    av_frame_move_ref(covering_frame, dec_v_frame);
                    has_covering = 1;
                    continue;
                }
                video_started = 1;
                if (f_pts > start_tick && has_covering) {
                    last_enc_pts = 0;
                    ret = encode_one_video_frame(&vconv, covering_frame, enc_v_frame, 0,
                        v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                        nom_out_dur, &output);
                    av_frame_unref(covering_frame);
                    has_covering = 0;
                    if (ret < 0) { av_frame_unref(dec_v_frame); goto cleanup; }
                }
            }
            if (f_pts >= end_tick) {
                av_frame_unref(dec_v_frame);
                break;
            }
            int64_t enc_pts = (f_pts <= start_tick) ? 0
                : av_rescale_q(f_pts - start_tick, in_v->time_base, enc_tb);
            if (last_enc_pts >= 0 && enc_pts <= last_enc_pts) enc_pts = last_enc_pts + 1;
            last_enc_pts = enc_pts;
            ret = encode_one_video_frame(&vconv, dec_v_frame, enc_v_frame, enc_pts,
                v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
                nom_out_dur, &output);
            av_frame_unref(dec_v_frame);
            if (ret < 0) goto cleanup;
        }
    }
    if (!video_started && has_covering) {
        last_enc_pts = 0;
        ret = encode_one_video_frame(&vconv, covering_frame, enc_v_frame, 0,
            v_enc, out_fmt, out_v, enc_pkt, &video_frames, &max_v_end_pts,
            nom_out_dur, &output);
        av_frame_unref(covering_frame);
        has_covering = 0;
        if (ret < 0) goto cleanup;
    }

    /* Flush video encoder */
    ret = avcodec_send_frame(v_enc, NULL);
    if (ret < 0 && ret != AVERROR_EOF) goto cleanup;
    ret = drain_video_encoder(v_enc, out_fmt, out_v, enc_pkt, &video_frames,
        &max_v_end_pts, nom_out_dur, &output);
    if (ret < 0) goto cleanup;

    /* Flush audio decoder, resampler, FIFO, and AAC encoder */
    if (in_a && out_a && a_dec && a_enc && swr && fifo) {
        if (!audio_done) {
            avcodec_send_packet(a_dec, NULL);
            for (;;) {
                ret = avcodec_receive_frame(a_dec, dec_a_frame);
                if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) { ret = 0; break; }
                if (ret < 0) goto cleanup;
                int64_t delay_48k = swr_get_delay(swr, 48000);
                int64_t frame_pts_48k = running_a_48k;
                int64_t a_ts = dec_a_frame->best_effort_timestamp;
                if (a_ts == AV_NOPTS_VALUE) a_ts = dec_a_frame->pts;
                if (a_ts != AV_NOPTS_VALUE) {
                    frame_pts_48k = av_rescale_q(a_ts, in_a->time_base, (AVRational){ 1, 48000 }) - delay_48k;
                }
                int max_out = (int)av_rescale_rnd(
                    swr_get_delay(swr, a_dec->sample_rate) + dec_a_frame->nb_samples,
                    48000, a_dec->sample_rate, AV_ROUND_UP) + 64;
                if (max_out > swr_buf_samples) {
                    if (swr_buf) { av_freep(&swr_buf[0]); av_freep(&swr_buf); }
                    ret = av_samples_alloc_array_and_samples(&swr_buf, NULL, out_channels,
                        max_out, AV_SAMPLE_FMT_FLTP, 0);
                    if (ret < 0) { av_frame_unref(dec_a_frame); goto cleanup; }
                    swr_buf_samples = max_out;
                }
                int out_nb = swr_convert(swr, swr_buf, max_out,
                    (const uint8_t **)dec_a_frame->extended_data, dec_a_frame->nb_samples);
                av_frame_unref(dec_a_frame);
                if (out_nb < 0) { ret = out_nb; goto cleanup; }
                running_a_48k = frame_pts_48k + out_nb;
                ret = feed_resampled_samples(swr_buf, out_nb, frame_pts_48k, start_48k, clip_dur_48k,
                    out_channels, &next_out_sample, &audio_done, fifo, a_enc, enc_a_frame,
                    out_fmt, out_a, enc_pkt, &aac_pts, &audio_packets, &output);
                if (ret < 0) goto cleanup;
                if (audio_done) break;
            }
        }
        /* Flush SwrContext */
        if (!audio_done && swr_buf && swr_buf_samples > 0) {
            int out_nb = swr_convert(swr, swr_buf, swr_buf_samples, NULL, 0);
            if (out_nb > 0) {
                ret = feed_resampled_samples(swr_buf, out_nb, running_a_48k, start_48k, clip_dur_48k,
                    out_channels, &next_out_sample, &audio_done, fifo, a_enc, enc_a_frame,
                    out_fmt, out_a, enc_pkt, &aac_pts, &audio_packets, &output);
                if (ret < 0) goto cleanup;
            }
        }
        ret = pump_audio_fifo(fifo, a_enc, enc_a_frame, out_fmt, out_a, enc_pkt,
            &aac_pts, clip_dur_48k, 1, &audio_packets, &output);
        if (ret < 0) goto cleanup;
        ret = avcodec_send_frame(a_enc, NULL);
        if (ret < 0 && ret != AVERROR_EOF) goto cleanup;
        ret = drain_audio_encoder(a_enc, out_fmt, out_a, enc_pkt, clip_dur_48k,
            &audio_packets, &output);
        if (ret < 0) goto cleanup;
    }

    if (video_frames == 0) {
        ret = AVERROR_EOF;
        goto cleanup;
    }

    ret = av_write_trailer(out_fmt);
    if (ret < 0) {
        if (output.last_errno != 0) ret = map_output_errno(output.last_errno);
        goto cleanup;
    }
    if (progress_packets) {
        atomic_store_explicit(progress_packets, seen_packets, memory_order_relaxed);
    }

    int64_t expected_out_dur = av_rescale_q(end_tick - start_tick, in_v->time_base, out_v->time_base);
    if (max_v_end_pts <= 0) max_v_end_pts = expected_out_dur > 0 ? expected_out_dur : nom_out_dur;

    out->actual_start_tick = start_tick;
    out->actual_end_tick = end_tick;
    out->out_duration_ticks = max_v_end_pts;
    out->video_frames = video_frames;
    out->audio_packets = audio_packets;
    out->src_width = (uint32_t)src_w;
    out->src_height = (uint32_t)src_h;
    out->out_width = (uint32_t)enc_w;
    out->out_height = (uint32_t)enc_h;
    out->out_tb_num = out_v->time_base.num;
    out->out_tb_den = out_v->time_base.den;
    out->out_fps_num = fps_num;
    out->out_fps_den = fps_den;
    out->has_audio = (out_a != NULL) ? 1 : 0;
    out->padded_odd_dim = padded;
    out->actual_mode = 1;
    ret = 0;

cleanup:
    if (swr_buf) {
        av_freep(&swr_buf[0]);
        av_freep(&swr_buf);
    }
    eb_vconv_free(&vconv);
    av_frame_free(&enc_a_frame);
    av_frame_free(&dec_a_frame);
    av_frame_free(&enc_v_frame);
    av_frame_free(&covering_frame);
    av_frame_free(&dec_v_frame);
    av_packet_free(&enc_pkt);
    av_packet_free(&pkt);
    av_audio_fifo_free(fifo);
    swr_free(&swr);
    avcodec_free_context(&a_enc);
    avcodec_free_context(&a_dec);
    avcodec_free_context(&v_enc);
    avcodec_free_context(&v_dec);
    eb_output_close(&output, &out_fmt);
    return ret;
}
