#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/mathematics.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>
#include "eb_input.h"

#define EB_IDX_HAS_AUDIO          (1u << 0)
#define EB_IDX_FRAME_INDEX_KNOWN  (1u << 1)
#define EB_IDX_FASTPATH_CONTAINER (1u << 2)
#define EB_IDX_PTS_EXACT          (1u << 3)
#define EB_IDX_VFR_SUSPECTED      (1u << 4)

#define EB_SCRUB_PREEMPTED        (-20001)
#define EB_ERR_PACKET_CAP         (-20003)
#define EB_ERR_KEYFRAME_CAP       (-20004)

#define EB_MAX_TOTAL_PACKETS      20000000ULL
#define EB_MAX_SCRUB_PACKETS      8192
#define EB_MAX_SCRUB_FRAMES       2048

typedef struct {
    int stream_index;
    int audio_stream_index;
    int width;
    int height;
    int base_num;
    int base_den;
    int fps_num;
    int fps_den;
    int codec_id;
    int audio_codec_id;
    int audio_sample_rate;
    int audio_channels;
    uint32_t flags;
    uint64_t total_video_packets;
    int64_t first_pts;
    int64_t last_pts;
    int64_t end_pts;
    uint32_t keyframe_count;
    int64_t *pts;
    int64_t *dts;
    int64_t *pos;
    uint32_t *frame_index;
    uint8_t *open_gop;
} EBIndexResult;

typedef struct {
    int64_t pts;
    int64_t dts;
    int64_t pos;
    uint32_t frame_index;
    uint8_t open_gop;
} EBKeyframeTmp;

static int cmp_kf_by_pts(const void *a, const void *b) {
    const EBKeyframeTmp *ka = (const EBKeyframeTmp *)a;
    const EBKeyframeTmp *kb = (const EBKeyframeTmp *)b;
    if (ka->pts < kb->pts) return -1;
    if (ka->pts > kb->pts) return 1;
    if (ka->pos < kb->pos) return -1;
    if (ka->pos > kb->pos) return 1;
    return 0;
}

void eb_index_free(EBIndexResult *res) {
    if (!res) return;
    free(res->pts);
    free(res->dts);
    free(res->pos);
    free(res->frame_index);
    free(res->open_gop);
    memset(res, 0, sizeof(*res));
}

static int push_kf(EBKeyframeTmp **arr, size_t *len, size_t *cap,
    uint32_t max_keyframes, EBKeyframeTmp entry) {
    if (*len >= (size_t)max_keyframes) return EB_ERR_KEYFRAME_CAP;
    if (*len == *cap) {
        size_t next = *cap ? (*cap * 2) : 256;
        if (next > (size_t)max_keyframes) next = (size_t)max_keyframes;
        if (next <= *cap || next > SIZE_MAX / sizeof(EBKeyframeTmp)) return AVERROR(ENOMEM);
        EBKeyframeTmp *grown = realloc(*arr, next * sizeof(EBKeyframeTmp));
        if (!grown) return AVERROR(ENOMEM);
        *arr = grown;
        *cap = next;
    }
    (*arr)[(*len)++] = entry;
    return 0;
}

static int64_t nominal_ticks(AVRational time_base, AVRational fps) {
    if (time_base.num <= 0 || time_base.den <= 0 || fps.num <= 0 || fps.den <= 0) return 1;
    int64_t t = av_rescale_q(1, av_inv_q(fps), time_base);
    return t > 0 ? t : 1;
}

static void normalize_fps(AVFormatContext *fmt, AVStream *st, uint64_t packet_count,
    int64_t span_ticks, int *fps_num, int *fps_den, uint32_t *flags) {
    AVRational r = av_guess_frame_rate(fmt, st, NULL);
    int bad = (r.num <= 0 || r.den <= 0 || (int64_t)r.num > (int64_t)r.den * 240);
    if (st->r_frame_rate.num > 0 && st->r_frame_rate.den > 0 &&
        st->avg_frame_rate.num > 0 && st->avg_frame_rate.den > 0) {
        double avg = av_q2d(st->avg_frame_rate);
        double real_fps = av_q2d(st->r_frame_rate);
        if (avg > 0.0 && real_fps > 0.0) {
            double diff = avg > real_fps ? (avg - real_fps) / real_fps : (real_fps - avg) / real_fps;
            if (diff > 0.02) *flags |= EB_IDX_VFR_SUSPECTED;
        }
    } else if (!bad && st->avg_frame_rate.num > 0 && st->avg_frame_rate.den > 0) {
        double avg = av_q2d(st->avg_frame_rate);
        double guess = av_q2d(r);
        if (avg > 0.0 && guess > 0.0) {
            double diff = avg > guess ? (avg - guess) / guess : (guess - avg) / guess;
            if (diff > 0.02) *flags |= EB_IDX_VFR_SUSPECTED;
        }
    }
    if (bad) {
        *flags |= EB_IDX_VFR_SUSPECTED;
    }
    if (bad && packet_count > 1 && span_ticks > 0 && st->time_base.num > 0 && st->time_base.den > 0) {
        __int128 num = (__int128)packet_count * (__int128)st->time_base.den;
        __int128 den = (__int128)span_ticks * (__int128)st->time_base.num;
        if (num > 0 && den > 0) {
            double approx = (double)num / (double)den;
            if (approx >= 1.0 && approx <= 240.0) {
                AVRational reduced = av_d2q(approx, 100000);
                if (reduced.num > 0 && reduced.den > 0) {
                    *fps_num = reduced.num;
                    *fps_den = reduced.den;
                    return;
                }
            }
        }
    }
    if (bad) {
        *fps_num = 30;
        *fps_den = 1;
    } else {
        *fps_num = r.num;
        *fps_den = r.den;
    }
}

static int find_video_stream(AVFormatContext *fmt, int requested) {
    if (requested >= 0) {
        if (requested >= (int)fmt->nb_streams) return AVERROR(EINVAL);
        AVStream *st = fmt->streams[requested];
        if (st->codecpar->codec_type != AVMEDIA_TYPE_VIDEO ||
            (st->disposition & AV_DISPOSITION_ATTACHED_PIC)) {
            return AVERROR(EINVAL);
        }
        return requested;
    }
    int best = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (best >= 0 && !(fmt->streams[best]->disposition & AV_DISPOSITION_ATTACHED_PIC)) {
        return best;
    }
    for (unsigned int i = 0; i < fmt->nb_streams; i++) {
        AVStream *st = fmt->streams[i];
        if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO &&
            !(st->disposition & AV_DISPOSITION_ATTACHED_PIC)) {
            return (int)i;
        }
    }
    return AVERROR_STREAM_NOT_FOUND;
}

static int finalize_keyframes(EBKeyframeTmp *tmp, size_t count, EBIndexResult *out) {
    if (count == 0) return AVERROR_INVALIDDATA;
    qsort(tmp, count, sizeof(EBKeyframeTmp), cmp_kf_by_pts);
    /* Deduplicate identical PTS keeping the earliest byte offset. */
    size_t unique = 0;
    for (size_t i = 0; i < count; i++) {
        if (unique > 0 && tmp[unique - 1].pts == tmp[i].pts) {
            tmp[unique - 1].open_gop |= tmp[i].open_gop;
            continue;
        }
        tmp[unique++] = tmp[i];
    }
    if (unique > UINT32_MAX) return AVERROR(ENOMEM);
    out->pts = malloc(unique * sizeof(int64_t));
    out->dts = malloc(unique * sizeof(int64_t));
    out->pos = malloc(unique * sizeof(int64_t));
    out->frame_index = malloc(unique * sizeof(uint32_t));
    out->open_gop = malloc(unique * sizeof(uint8_t));
    if (!out->pts || !out->dts || !out->pos || !out->frame_index || !out->open_gop) {
        eb_index_free(out);
        return AVERROR(ENOMEM);
    }
    for (size_t i = 0; i < unique; i++) {
        out->pts[i] = tmp[i].pts;
        out->dts[i] = tmp[i].dts;
        out->pos[i] = tmp[i].pos;
        out->frame_index[i] = tmp[i].frame_index;
        out->open_gop[i] = tmp[i].open_gop ? 1 : 0;
    }
    out->keyframe_count = (uint32_t)unique;
    return 0;
}

static int try_fastpath_index(AVFormatContext *fmt, int video_stream,
    uint64_t max_video_packets, uint32_t max_keyframes, EBCancel *cancel,
    EBKeyframeTmp **kfs, size_t *kf_len, size_t *kf_cap, EBIndexResult *out) {
    AVStream *st = fmt->streams[video_stream];
    const char *name = fmt->iformat ? fmt->iformat->name : "";
    int is_mkv = name && (strstr(name, "matroska") != NULL || strstr(name, "webm") != NULL);
    int is_mp4 = name && (strstr(name, "mov") != NULL || strstr(name, "mp4") != NULL);
    if (!is_mkv && !is_mp4) return 0;

    int nb_entries = avformat_index_get_entries_count(st);
    if (nb_entries <= 0) return 0;

    if (is_mp4) {
        if ((uint64_t)nb_entries > max_video_packets) return EB_ERR_PACKET_CAP;
        if (st->codecpar->video_delay != 0) return 0;
        /* Probe up to 16 non-discarded video packets to verify pts == dts and non-fragmented index. */
        AVPacket *pkt = av_packet_alloc();
        if (!pkt) return AVERROR(ENOMEM);
        for (unsigned int i = 0; i < fmt->nb_streams; i++) {
            if ((int)i != video_stream) fmt->streams[i]->discard = AVDISCARD_ALL;
        }
        int checked = 0;
        int ok = 1;
        int64_t first_probe_pts = AV_NOPTS_VALUE;
        while (checked < 16) {
            if (eb_cancelled(cancel)) { av_packet_free(&pkt); return AVERROR_EXIT; }
            int r = av_read_frame(fmt, pkt);
            if (r == AVERROR_EOF) break;
            if (r < 0) { ok = 0; break; }
            if (pkt->stream_index != video_stream || (pkt->flags & AV_PKT_FLAG_DISCARD)) {
                av_packet_unref(pkt);
                continue;
            }
            if (pkt->pts == AV_NOPTS_VALUE || pkt->dts == AV_NOPTS_VALUE || pkt->pts != pkt->dts) {
                ok = 0;
                av_packet_unref(pkt);
                break;
            }
            if (first_probe_pts == AV_NOPTS_VALUE || pkt->pts < first_probe_pts) {
                first_probe_pts = pkt->pts;
            }
            checked++;
            av_packet_unref(pkt);
        }
        av_packet_free(&pkt);
        if (!ok || checked == 0) return 0;
        /* Reject fragmented MP4s whose index grows lazily during reading. */
        if (avformat_index_get_entries_count(st) != nb_entries) return 0;

        uint64_t vid_count = 0;
        int64_t first_pts = AV_NOPTS_VALUE;
        int64_t last_pts = AV_NOPTS_VALUE;
        int have_discard_kf = 0;
        EBKeyframeTmp discard_kf = { 0 };
        for (int i = 0; i < nb_entries; i++) {
            if ((i & 4095) == 0 && eb_cancelled(cancel)) return AVERROR_EXIT;
            const AVIndexEntry *e = avformat_index_get_entry(st, i);
            if (!e) continue;
            if (e->timestamp == AV_NOPTS_VALUE) { *kf_len = 0; return 0; }
            if (e->flags & AVINDEX_DISCARD_FRAME) {
                if (e->flags & AVINDEX_KEYFRAME) {
                    discard_kf = (EBKeyframeTmp){
                        .pts = e->timestamp,
                        .dts = e->timestamp,
                        .pos = e->pos,
                        .frame_index = 0,
                        .open_gop = 1
                    };
                    have_discard_kf = 1;
                }
                continue;
            }
            if (vid_count >= max_video_packets) return EB_ERR_PACKET_CAP;
            if (first_pts == AV_NOPTS_VALUE || e->timestamp < first_pts) first_pts = e->timestamp;
            if (last_pts == AV_NOPTS_VALUE || e->timestamp > last_pts) last_pts = e->timestamp;
            if (e->flags & AVINDEX_KEYFRAME) {
                have_discard_kf = 0;
                EBKeyframeTmp item = {
                    .pts = e->timestamp,
                    .dts = e->timestamp,
                    .pos = e->pos,
                    .frame_index = vid_count <= UINT32_MAX ? (uint32_t)vid_count : UINT32_MAX,
                    .open_gop = 0
                };
                int pr = push_kf(kfs, kf_len, kf_cap, max_keyframes, item);
                if (pr < 0) return pr;
            } else if (have_discard_kf) {
                /* Retain pre-roll edit-list keyframe so the opening GOP stays seekable. */
                int pr = push_kf(kfs, kf_len, kf_cap, max_keyframes, discard_kf);
                if (pr < 0) return pr;
                have_discard_kf = 0;
            }
            vid_count++;
        }
        if (*kf_len == 0 || first_pts == AV_NOPTS_VALUE) { *kf_len = 0; return 0; }
        if (first_probe_pts != first_pts) { *kf_len = 0; return 0; }
        if (st->nb_frames > 0 && vid_count != (uint64_t)st->nb_frames) { *kf_len = 0; return 0; }
        int64_t step = nominal_ticks(st->time_base, av_guess_frame_rate(fmt, st, NULL));
        int64_t end_pts = (last_pts <= INT64_MAX - step) ? (last_pts + step) : last_pts;
        int64_t container_dur = 0;
        if (st->duration > 0) {
            container_dur = st->duration;
        } else if (fmt->duration > 0) {
            container_dur = av_rescale_q(fmt->duration, AV_TIME_BASE_Q, st->time_base);
        }
        if (container_dur > 0) {
            int64_t origin = (st->start_time != AV_NOPTS_VALUE) ? st->start_time : first_pts;
            __int128 st_end128 = (__int128)origin + (__int128)container_dur;
            __int128 max_allowed = (__int128)last_pts + (__int128)step * 3;
            /* If container duration extends significantly past indexed packets, fall back to full scan (fMP4/sidx). */
            if (st_end128 > max_allowed) { *kf_len = 0; return 0; }
            if (st_end128 > (__int128)end_pts && st_end128 <= INT64_MAX) {
                end_pts = (int64_t)st_end128;
            }
        }
        out->flags |= EB_IDX_FASTPATH_CONTAINER | EB_IDX_FRAME_INDEX_KNOWN | EB_IDX_PTS_EXACT;
        out->total_video_packets = vid_count;
        out->first_pts = first_pts;
        out->last_pts = last_pts;
        out->end_pts = end_pts;
        return 1;
    }

    /* MKV / WebM Cues fast path:
       - Require video_delay == 0 (Open-GOP B-frame MKV must use full demux scan so open_gop & dts are exact).
       - Trigger deferred Cues parsing before reading st->index_entries.
       - Verify container duration and Cue coverage so cueless/truncated MKVs fall back cleanly. */
    if (st->codecpar->video_delay != 0) return 0;
    int64_t dur_ticks = 0;
    if (st->duration > 0) {
        dur_ticks = st->duration;
    } else if (fmt->duration > 0) {
        dur_ticks = av_rescale_q(fmt->duration, AV_TIME_BASE_Q, st->time_base);
    }
    if (dur_ticks <= 0) return 0;

    int before_entries = nb_entries;
    if (eb_cancelled(cancel)) return AVERROR_EXIT;
    (void)av_seek_frame(fmt, video_stream, 0, AVSEEK_FLAG_BACKWARD);
    if (eb_cancelled(cancel)) return AVERROR_EXIT;
    nb_entries = avformat_index_get_entries_count(st);
    int64_t ten_sec = av_rescale_q(10, (AVRational){ 1, 1 }, st->time_base);
    if (nb_entries < 2) return 0;
    /* If seek did not expand the probed index on a short/cueless MKV, prefer exact demux scan. */
    if (nb_entries <= before_entries && dur_ticks <= ten_sec) return 0;

    int64_t first_pts = AV_NOPTS_VALUE;
    int64_t last_pts = AV_NOPTS_VALUE;
    for (int i = 0; i < nb_entries; i++) {
        if ((i & 4095) == 0 && eb_cancelled(cancel)) return AVERROR_EXIT;
        const AVIndexEntry *e = avformat_index_get_entry(st, i);
        if (!e || (e->flags & AVINDEX_DISCARD_FRAME)) continue;
        if (e->timestamp == AV_NOPTS_VALUE) continue;
        if (e->flags & AVINDEX_KEYFRAME) {
            if (first_pts == AV_NOPTS_VALUE || e->timestamp < first_pts) first_pts = e->timestamp;
            if (last_pts == AV_NOPTS_VALUE || e->timestamp > last_pts) last_pts = e->timestamp;
            EBKeyframeTmp item = {
                .pts = e->timestamp,
                .dts = AV_NOPTS_VALUE,
                .pos = e->pos,
                .frame_index = 0,
                .open_gop = 0
            };
            int pr = push_kf(kfs, kf_len, kf_cap, max_keyframes, item);
            if (pr < 0) return pr;
        }
    }
    if (*kf_len < 2 || first_pts == AV_NOPTS_VALUE) { *kf_len = 0; return 0; }
    /* Verify Cue span actually covers the recording duration (reject partial probed entries). */
    __int128 covered = (__int128)last_pts - (__int128)first_pts;
    __int128 uncovered_tail = (__int128)dur_ticks - covered;
    __int128 max_gap = (__int128)ten_sec > ((__int128)dur_ticks / 4)
        ? (__int128)ten_sec : ((__int128)dur_ticks / 4);
    if (uncovered_tail > max_gap) { *kf_len = 0; return 0; }

    int64_t step = nominal_ticks(st->time_base, av_guess_frame_rate(fmt, st, NULL));
    int64_t end_pts = (last_pts <= INT64_MAX - step) ? (last_pts + step) : last_pts;
    if (dur_ticks > 0 && first_pts <= INT64_MAX - dur_ticks) {
        int64_t dur_end = first_pts + dur_ticks;
        if (dur_end > end_pts) end_pts = dur_end;
    }
    if (end_pts <= first_pts) { *kf_len = 0; return 0; }
    out->flags |= EB_IDX_FASTPATH_CONTAINER | EB_IDX_PTS_EXACT;
    out->total_video_packets = 0;
    out->first_pts = first_pts;
    out->last_pts = last_pts;
    out->end_pts = end_pts;
    return 1;
}

int eb_index_packets(int descriptor, const char *label, int requested_stream,
    uint64_t max_video_packets, uint32_t max_keyframes, int force_scan,
    EBCancel *cancel, _Atomic uint64_t *progress_packets, EBIndexResult *out) {
    if (!out || max_video_packets == 0 || max_keyframes == 0) return AVERROR(EINVAL);
    memset(out, 0, sizeof(*out));
    out->audio_stream_index = -1;

    EBInput input;
    EBInputOptions opts = {
        .avio_buffer_bytes = 1024 * 1024,
        .max_index_size = 128u * 1024u * 1024u,
        .fadvise_sequential = 1,
        .fadvise_dontneed_on_close = 1
    };
    int ret = eb_input_open_opts(&input, descriptor, label, cancel, &opts);
    if (ret < 0) {
        eb_input_close(&input);
        return ret;
    }

    AVFormatContext *fmt = input.format;
    int video_stream = find_video_stream(fmt, requested_stream);
    if (video_stream < 0) {
        eb_input_close(&input);
        return video_stream;
    }
    AVStream *st = fmt->streams[video_stream];
    AVCodecParameters *vpar = st->codecpar;
    if (vpar->width <= 0 || vpar->height <= 0 || vpar->width > 8192 || vpar->height > 8192 ||
        (int64_t)vpar->width * (int64_t)vpar->height > 67108864LL ||
        st->time_base.num <= 0 || st->time_base.den <= 0) {
        eb_input_close(&input);
        return AVERROR(EINVAL);
    }

    out->stream_index = video_stream;
    out->width = vpar->width;
    out->height = vpar->height;
    out->base_num = st->time_base.num;
    out->base_den = st->time_base.den;
    out->codec_id = (int)vpar->codec_id;

    int audio_stream = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, video_stream, NULL, 0);
    if (audio_stream >= 0) {
        AVCodecParameters *apar = fmt->streams[audio_stream]->codecpar;
        out->audio_stream_index = audio_stream;
        out->audio_codec_id = (int)apar->codec_id;
        out->audio_sample_rate = apar->sample_rate;
        out->audio_channels = apar->ch_layout.nb_channels;
        out->flags |= EB_IDX_HAS_AUDIO;
    }

    EBKeyframeTmp *kfs = NULL;
    size_t kf_len = 0, kf_cap = 0;

    int used_fastpath = 0;
    if (!force_scan) {
        int fp = try_fastpath_index(fmt, video_stream, max_video_packets, max_keyframes,
            cancel, &kfs, &kf_len, &kf_cap, out);
        if (fp < 0) {
            free(kfs);
            eb_input_close(&input);
            return fp;
        }
        used_fastpath = fp;
    }

    if (!used_fastpath) {
        kf_len = 0;
        /* Reopen cleanly before full demux scan; keep bounded index for Matroska so
           matroskadec records true Cluster byte offsets for each keyframe. */
        const char *fmt_name = (fmt->iformat && fmt->iformat->name) ? fmt->iformat->name : "";
        int scan_is_mkv = (strstr(fmt_name, "matroska") != NULL || strstr(fmt_name, "webm") != NULL);
        eb_input_close(&input);
        EBInputOptions scan_opts = {
            .avio_buffer_bytes = 1024 * 1024,
            .max_index_size = scan_is_mkv ? (32u * 1024u * 1024u) : 0u,
            .fadvise_sequential = 1,
            .fadvise_dontneed_on_close = 1
        };
        ret = eb_input_open_opts(&input, descriptor, label, cancel, &scan_opts);
        if (ret < 0) {
            free(kfs);
            eb_input_close(&input);
            return ret;
        }
        fmt = input.format;
        if (video_stream >= (int)fmt->nb_streams) {
            free(kfs);
            eb_input_close(&input);
            return AVERROR(EINVAL);
        }
        st = fmt->streams[video_stream];
        if (!scan_is_mkv) fmt->max_index_size = 0;
        for (unsigned int i = 0; i < fmt->nb_streams; i++) {
            if ((int)i != video_stream) fmt->streams[i]->discard = AVDISCARD_ALL;
        }

        AVPacket *pkt = av_packet_alloc();
        if (!pkt) {
            free(kfs);
            eb_input_close(&input);
            return AVERROR(ENOMEM);
        }

        uint64_t total_packets = 0;
        uint64_t video_packets = 0;
        int64_t first_pts = AV_NOPTS_VALUE;
        int64_t last_pts = AV_NOPTS_VALUE;
        int64_t end_pts = AV_NOPTS_VALUE;
        int have_last_kf = 0;
        size_t last_kf_idx = 0;
        int64_t last_kf_pts = AV_NOPTS_VALUE;
        int have_discard_kf = 0;
        EBKeyframeTmp discard_kf = { 0 };
        int all_pts_present = 1;

        for (;;) {
            if (eb_cancelled(cancel)) { ret = AVERROR_EXIT; break; }
            ret = av_read_frame(fmt, pkt);
            if (ret == AVERROR_EOF) { ret = 0; break; }
            if (ret < 0) break;
            total_packets++;
            if (total_packets > EB_MAX_TOTAL_PACKETS) {
                av_packet_unref(pkt);
                ret = EB_ERR_PACKET_CAP;
                break;
            }
            if (pkt->stream_index != video_stream) {
                av_packet_unref(pkt);
                continue;
            }
            int64_t pts = pkt->pts;
            if (pts == AV_NOPTS_VALUE) {
                all_pts_present = 0;
                pts = pkt->dts;
            }
            if (pkt->flags & AV_PKT_FLAG_DISCARD) {
                if ((pkt->flags & AV_PKT_FLAG_KEY) && pts != AV_NOPTS_VALUE) {
                    discard_kf = (EBKeyframeTmp){
                        .pts = pts,
                        .dts = pkt->dts,
                        .pos = pkt->pos,
                        .frame_index = 0,
                        .open_gop = 1
                    };
                    have_discard_kf = 1;
                }
                av_packet_unref(pkt);
                continue;
            }
            if (video_packets >= max_video_packets) {
                av_packet_unref(pkt);
                ret = EB_ERR_PACKET_CAP;
                break;
            }
            if (pts == AV_NOPTS_VALUE) {
                av_packet_unref(pkt);
                ret = AVERROR_INVALIDDATA;
                break;
            }
            if (first_pts == AV_NOPTS_VALUE || pts < first_pts) first_pts = pts;
            if (last_pts == AV_NOPTS_VALUE || pts > last_pts) last_pts = pts;
            int64_t dur = pkt->duration > 0 ? pkt->duration : 0;
            int64_t pkt_end = (pts <= INT64_MAX - dur) ? (pts + dur) : pts;
            if (end_pts == AV_NOPTS_VALUE || pkt_end > end_pts) end_pts = pkt_end;

            if (pkt->flags & AV_PKT_FLAG_KEY) {
                have_discard_kf = 0;
                int64_t kf_pos = pkt->pos;
                if (scan_is_mkv) {
                    int idx_n = avformat_index_get_entries_count(st);
                    if (idx_n > 0) {
                        const AVIndexEntry *last_e = avformat_index_get_entry(st, idx_n - 1);
                        if (last_e && (last_e->flags & AVINDEX_KEYFRAME) &&
                            last_e->timestamp == pts && last_e->pos >= 0) {
                            kf_pos = last_e->pos;
                        }
                    }
                }
                EBKeyframeTmp item = {
                    .pts = pts,
                    .dts = pkt->dts,
                    .pos = kf_pos,
                    .frame_index = video_packets <= UINT32_MAX ? (uint32_t)video_packets : UINT32_MAX,
                    .open_gop = 0
                };
                ret = push_kf(&kfs, &kf_len, &kf_cap, max_keyframes, item);
                if (ret < 0) {
                    av_packet_unref(pkt);
                    break;
                }
                have_last_kf = 1;
                last_kf_idx = kf_len - 1;
                last_kf_pts = pts;
            } else {
                if (have_discard_kf) {
                    /* Retain pre-roll edit-list keyframe so the opening GOP stays seekable. */
                    ret = push_kf(&kfs, &kf_len, &kf_cap, max_keyframes, discard_kf);
                    if (ret < 0) {
                        av_packet_unref(pkt);
                        break;
                    }
                    have_last_kf = 1;
                    last_kf_idx = kf_len - 1;
                    last_kf_pts = discard_kf.pts;
                    have_discard_kf = 0;
                }
                if (have_last_kf && pts < last_kf_pts) {
                    kfs[last_kf_idx].open_gop = 1;
                }
            }

            video_packets++;
            if (progress_packets && (video_packets & 255) == 0) {
                atomic_store_explicit(progress_packets, video_packets, memory_order_relaxed);
            }
            av_packet_unref(pkt);
        }
        av_packet_free(&pkt);
        if (ret < 0) {
            free(kfs);
            eb_input_close(&input);
            return ret;
        }
        if (progress_packets) {
            atomic_store_explicit(progress_packets, video_packets, memory_order_relaxed);
        }
        if (video_packets == 0 || first_pts == AV_NOPTS_VALUE) {
            free(kfs);
            eb_input_close(&input);
            return AVERROR_INVALIDDATA;
        }
        int64_t step = nominal_ticks(st->time_base, av_guess_frame_rate(fmt, st, NULL));
        if (end_pts <= last_pts) {
            end_pts = (last_pts <= INT64_MAX - step) ? (last_pts + step) : last_pts;
        }
        out->flags |= EB_IDX_FRAME_INDEX_KNOWN;
        if (all_pts_present) out->flags |= EB_IDX_PTS_EXACT;
        out->total_video_packets = video_packets;
        out->first_pts = first_pts;
        out->last_pts = last_pts;
        out->end_pts = end_pts;
    }

    int64_t span = 0;
    if (out->end_pts > out->first_pts) {
        __int128 diff = (__int128)out->end_pts - (__int128)out->first_pts;
        span = diff > INT64_MAX ? INT64_MAX : (int64_t)diff;
    }
    normalize_fps(fmt, st, out->total_video_packets, span,
        &out->fps_num, &out->fps_den, &out->flags);

    ret = finalize_keyframes(kfs, kf_len, out);
    free(kfs);
    eb_input_close(&input);
    return ret;
}

/* =========================== ClipScrubber =========================== */

typedef struct {
    EBInput input;
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *frame;
    AVFrame *prev_frame;
    AVFrame *pending_frame;
    AVFrame *converted;
    struct SwsContext *sws;
    int stream;
    int dst_width;
    int dst_height;
    int sws_src_w;
    int sws_src_h;
    int sws_src_fmt;
    int sws_colorspace;
    int sws_range;
    int sws_flags;
    int has_pending;
    int decoder_needs_seek;
    int64_t last_decoded_pts;
    int64_t current_gop_kf_pts;
} EBScrubber;

static int64_t frame_pts(const AVFrame *f) {
    if (!f) return AV_NOPTS_VALUE;
    return (f->best_effort_timestamp != AV_NOPTS_VALUE) ? f->best_effort_timestamp : f->pts;
}

static int64_t effective_seek_ts(int64_t keyframe_pts, int64_t keyframe_dts) {
    if (keyframe_dts != AV_NOPTS_VALUE && keyframe_dts < keyframe_pts) {
        return keyframe_dts;
    }
    return keyframe_pts;
}

static int scrubber_preempted(EBScrubber *s, const _Atomic uint64_t *latest_serial,
    uint64_t request_serial) {
    if (eb_input_interrupted(&s->input)) return AVERROR_EXIT;
    if (latest_serial &&
        atomic_load_explicit(latest_serial, memory_order_acquire) != request_serial) {
        s->decoder_needs_seek = 1;
        s->has_pending = 0;
        return EB_SCRUB_PREEMPTED;
    }
    return 0;
}

void eb_scrubber_close(EBScrubber *s) {
    if (!s) return;
    sws_freeContext(s->sws);
    av_frame_free(&s->frame);
    av_frame_free(&s->prev_frame);
    av_frame_free(&s->pending_frame);
    av_frame_free(&s->converted);
    av_packet_free(&s->packet);
    avcodec_free_context(&s->codec);
    eb_input_close(&s->input);
    free(s);
}

static void compute_preview_dims(int src_w, int src_h, int max_w, int max_h,
    int *out_w, int *out_h) {
    if (max_w <= 0) max_w = 960;
    if (max_h <= 0) max_h = 540;
    if (src_w <= max_w && src_h <= max_h) {
        *out_w = src_w;
        *out_h = src_h;
        return;
    }
    int64_t w_by_h = ((int64_t)src_w * (int64_t)max_h) / (int64_t)src_h;
    int64_t h_by_w = ((int64_t)src_h * (int64_t)max_w) / (int64_t)src_w;
    if (w_by_h <= max_w) {
        *out_w = w_by_h < 1 ? 1 : (int)w_by_h;
        *out_h = max_h;
    } else {
        *out_w = max_w;
        *out_h = h_by_w < 1 ? 1 : (int)h_by_w;
    }
}

EBScrubber *eb_scrubber_open(int descriptor, const char *label, int stream_index,
    int max_width, int max_height, EBCancel *cancel,
    int *out_dst_width, int *out_dst_height, int *error) {
    EBScrubber *s = calloc(1, sizeof(*s));
    int ret = AVERROR(ENOMEM);
    if (!s) { if (error) *error = ret; return NULL; }
    s->input.descriptor = -1;
    s->sws_src_fmt = AV_PIX_FMT_NONE;
    s->last_decoded_pts = AV_NOPTS_VALUE;
    s->current_gop_kf_pts = AV_NOPTS_VALUE;
    s->decoder_needs_seek = 1;

    EBInputOptions opts = {
        .avio_buffer_bytes = 256 * 1024,
        .max_index_size = 128u * 1024u * 1024u,
        .fadvise_sequential = 0,
        .fadvise_dontneed_on_close = 0
    };
    if ((ret = eb_input_open_opts(&s->input, descriptor, label, cancel, &opts)) < 0) goto failed;

    AVFormatContext *fmt = s->input.format;
    int selected = find_video_stream(fmt, stream_index);
    if (selected < 0) { ret = selected; goto failed; }
    s->stream = selected;
    for (unsigned int i = 0; i < fmt->nb_streams; i++) {
        if ((int)i != selected) fmt->streams[i]->discard = AVDISCARD_ALL;
    }

    AVCodecParameters *par = fmt->streams[selected]->codecpar;
    if (par->width <= 0 || par->height <= 0 || par->width > 8192 || par->height > 8192 ||
        (int64_t)par->width * (int64_t)par->height > 67108864LL) {
        ret = AVERROR(EINVAL);
        goto failed;
    }
    const AVCodec *decoder = avcodec_find_decoder(par->codec_id);
    if (!decoder) { ret = AVERROR_DECODER_NOT_FOUND; goto failed; }
    s->codec = avcodec_alloc_context3(decoder);
    if (!s->codec) { ret = AVERROR(ENOMEM); goto failed; }
    if ((ret = avcodec_parameters_to_context(s->codec, par)) < 0) goto failed;
    s->codec->pkt_timebase = fmt->streams[selected]->time_base;
    s->codec->thread_type = FF_THREAD_SLICE;
    s->codec->thread_count = 2;
    s->codec->max_pixels = 67108864LL;
    if ((ret = avcodec_open2(s->codec, decoder, NULL)) < 0) goto failed;

    s->packet = av_packet_alloc();
    s->frame = av_frame_alloc();
    s->prev_frame = av_frame_alloc();
    s->pending_frame = av_frame_alloc();
    if (!s->packet || !s->frame || !s->prev_frame || !s->pending_frame) {
        ret = AVERROR(ENOMEM);
        goto failed;
    }

    compute_preview_dims(par->width, par->height, max_width, max_height,
        &s->dst_width, &s->dst_height);
    if (out_dst_width) *out_dst_width = s->dst_width;
    if (out_dst_height) *out_dst_height = s->dst_height;
    if (error) *error = 0;
    return s;

failed:
    eb_scrubber_close(s);
    if (error) *error = ret;
    return NULL;
}

int eb_scrubber_seed_keyframes(EBScrubber *s, const int64_t *pts, const int64_t *dts,
    const int64_t *pos, uint32_t count) {
    if (!s || !s->input.format) return AVERROR(EINVAL);
    if (count > 0 && (!pts || !pos)) return AVERROR(EINVAL);
    AVFormatContext *fmt = s->input.format;
    AVStream *st = fmt->streams[s->stream];
    const char *name = (fmt->iformat && fmt->iformat->name) ? fmt->iformat->name : "";
    int is_mkv = (strstr(name, "matroska") != NULL || strstr(name, "webm") != NULL);
    if (is_mkv) {
        /* Trigger deferred Cues parsing first so we know if container Cues already exist. */
        (void)av_seek_frame(fmt, s->stream, 0, AVSEEK_FLAG_BACKWARD);
    }
    int existing = avformat_index_get_entries_count(st);
    if ((uint32_t)existing >= count && existing > 0) return 0;
    for (uint32_t i = 0; i < count; i++) {
        if (pos[i] < 0) continue;
        int64_t ts = is_mkv
            ? pts[i]
            : ((dts && dts[i] != AV_NOPTS_VALUE) ? dts[i] : pts[i]);
        if (ts == AV_NOPTS_VALUE) continue;
        int r = av_add_index_entry(st, pos[i], ts, 0, 0, AVINDEX_KEYFRAME);
        if (r < 0) return r;
    }
    return 0;
}

static enum AVPixelFormat normalize_yuvj(enum AVPixelFormat fmt, int *full_range) {
    switch (fmt) {
        case AV_PIX_FMT_YUVJ420P: *full_range = 1; return AV_PIX_FMT_YUV420P;
        case AV_PIX_FMT_YUVJ422P: *full_range = 1; return AV_PIX_FMT_YUV422P;
        case AV_PIX_FMT_YUVJ444P: *full_range = 1; return AV_PIX_FMT_YUV444P;
        case AV_PIX_FMT_YUVJ440P: *full_range = 1; return AV_PIX_FMT_YUV440P;
        default: return fmt;
    }
}

static int scale_frame_to_rgba(EBScrubber *s, AVFrame *f, uint8_t *rgba_out,
    size_t capacity, int fast_scale) {
    if (!s || !f || !f->data[0] || !rgba_out) return AVERROR(EINVAL);
    if (f->width <= 0 || f->height <= 0 || f->width > 8192 || f->height > 8192 ||
        (int64_t)f->width * (int64_t)f->height > 67108864LL) {
        return AVERROR(EINVAL);
    }
    if (s->dst_width <= 0 || s->dst_height <= 0 || s->dst_width > 8192 || s->dst_height > 8192 ||
        (int64_t)s->dst_width * (int64_t)s->dst_height > 67108864LL) {
        return AVERROR(EINVAL);
    }
    size_t row_bytes = (size_t)s->dst_width * 4u;
    size_t needed = row_bytes * (size_t)s->dst_height;
    if (capacity < needed) return AVERROR(ENOBUFS);

    int full_range = (f->color_range == AVCOL_RANGE_JPEG);
    enum AVPixelFormat src_fmt = normalize_yuvj((enum AVPixelFormat)f->format, &full_range);
    const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(src_fmt);
    int is_yuv = desc && !(desc->flags & AV_PIX_FMT_FLAG_RGB) && desc->nb_components >= 3;

    const AVCodecParameters *par = s->input.format->streams[s->stream]->codecpar;
    int cs = f->colorspace;
    if (cs == AVCOL_SPC_UNSPECIFIED) cs = par->color_space;
    if (f->color_range == AVCOL_RANGE_UNSPECIFIED && par->color_range == AVCOL_RANGE_JPEG) {
        full_range = 1;
    }
    int sws_cs = cs == AVCOL_SPC_BT709 ? SWS_CS_ITU709 :
        cs == AVCOL_SPC_BT2020_NCL ? SWS_CS_BT2020 :
        cs == AVCOL_SPC_FCC ? SWS_CS_FCC :
        cs == AVCOL_SPC_SMPTE240M ? SWS_CS_SMPTE240M :
        (cs == AVCOL_SPC_UNSPECIFIED && (f->width >= 1280 || f->height >= 720))
            ? SWS_CS_ITU709 : SWS_CS_ITU601;

    int flags = fast_scale ? SWS_FAST_BILINEAR : SWS_BILINEAR;
    struct SwsContext *prev_sws = s->sws;
    s->sws = sws_getCachedContext(s->sws, f->width, f->height, src_fmt,
        s->dst_width, s->dst_height, AV_PIX_FMT_RGBA, flags, NULL, NULL, NULL);
    if (!s->sws) {
        s->sws_src_fmt = AV_PIX_FMT_NONE;
        s->sws_flags = 0;
        return AVERROR(ENOMEM);
    }

    if (is_yuv && (s->sws != prev_sws || s->sws_flags != flags ||
            s->sws_src_w != f->width || s->sws_src_h != f->height ||
            s->sws_src_fmt != (int)src_fmt || s->sws_colorspace != sws_cs ||
            s->sws_range != full_range)) {
        const int *coeffs = sws_getCoefficients(sws_cs);
        int ret = sws_setColorspaceDetails(s->sws, coeffs, full_range, coeffs, 1, 0, 1 << 16, 1 << 16);
        if (ret < 0) return ret;
        s->sws_src_w = f->width;
        s->sws_src_h = f->height;
        s->sws_src_fmt = (int)src_fmt;
        s->sws_colorspace = sws_cs;
        s->sws_range = full_range;
        s->sws_flags = flags;
    } else if (!is_yuv) {
        s->sws_src_w = f->width;
        s->sws_src_h = f->height;
        s->sws_src_fmt = (int)src_fmt;
        s->sws_flags = flags;
    }

    if (s->converted && (!s->converted->data[0] ||
            s->converted->format != AV_PIX_FMT_RGBA ||
            s->converted->width != s->dst_width ||
            s->converted->height != s->dst_height)) {
        av_frame_free(&s->converted);
    }
    if (!s->converted) {
        s->converted = av_frame_alloc();
        if (!s->converted) return AVERROR(ENOMEM);
        s->converted->format = AV_PIX_FMT_RGBA;
        s->converted->width = s->dst_width;
        s->converted->height = s->dst_height;
        int ret = av_frame_get_buffer(s->converted, 64);
        if (ret < 0) {
            av_frame_free(&s->converted);
            return ret;
        }
    }
    if (!s->converted->data[0] || s->converted->linesize[0] < 0 ||
        (size_t)s->converted->linesize[0] < row_bytes) {
        return AVERROR(EIO);
    }

    int rows = sws_scale(s->sws, (const uint8_t * const *)f->data, f->linesize,
        0, f->height, s->converted->data, s->converted->linesize);
    if (rows < 0) return rows;
    if (rows != s->dst_height) return AVERROR(EIO);
    if (eb_input_interrupted(&s->input)) return AVERROR_EXIT;

    size_t src_stride = (size_t)s->converted->linesize[0];
    for (int row = 0; row < s->dst_height; row++) {
        memcpy(rgba_out + (size_t)row * row_bytes,
            s->converted->data[0] + (size_t)row * src_stride,
            row_bytes);
    }
    return (int)needed;
}

static void scrubber_invalidate(EBScrubber *s) {
    s->decoder_needs_seek = 1;
    s->has_pending = 0;
    s->last_decoded_pts = AV_NOPTS_VALUE;
    s->current_gop_kf_pts = AV_NOPTS_VALUE;
    if (s->pending_frame) av_frame_unref(s->pending_frame);
}

static int scrubber_seek_to(EBScrubber *s, int64_t ts) {
    s->decoder_needs_seek = 1;
    int ret = avformat_seek_file(s->input.format, s->stream, INT64_MIN, ts, ts, 0);
    if (ret < 0) {
        ret = av_seek_frame(s->input.format, s->stream, ts, AVSEEK_FLAG_BACKWARD);
    }
    if (ret < 0) {
        scrubber_invalidate(s);
        return ret;
    }
    avcodec_flush_buffers(s->codec);
    av_packet_unref(s->packet);
    av_frame_unref(s->frame);
    av_frame_unref(s->prev_frame);
    av_frame_unref(s->pending_frame);
    s->has_pending = 0;
    s->last_decoded_pts = AV_NOPTS_VALUE;
    return 0;
}

static int receive_one_frame(EBScrubber *s, AVFrame *dst,
    const _Atomic uint64_t *latest_serial, uint64_t request_serial,
    int *packets_used, int64_t target_pts, int64_t reorder_margin,
    int allow_nonref_skip, int *used_nonref_skip) {
    int draining = 0;
    for (;;) {
        int pre = scrubber_preempted(s, latest_serial, request_serial);
        if (pre < 0) return pre;
        int ret = avcodec_receive_frame(s->codec, dst);
        if (ret == 0) return 0;
        if (ret != AVERROR(EAGAIN)) return ret;
        if (draining) return AVERROR_EOF;

        for (;;) {
            pre = scrubber_preempted(s, latest_serial, request_serial);
            if (pre < 0) return pre;
            if (*packets_used >= EB_MAX_SCRUB_PACKETS) return AVERROR(ERANGE);
            ret = av_read_frame(s->input.format, s->packet);
            if (ret == AVERROR_EOF) {
                draining = 1;
                s->codec->skip_frame = AVDISCARD_DEFAULT;
                ret = avcodec_send_packet(s->codec, NULL);
                break;
            }
            if (ret < 0) return ret;
            (*packets_used)++;
            if (s->packet->stream_index != s->stream) {
                av_packet_unref(s->packet);
                continue;
            }
            if (allow_nonref_skip && s->packet->pts != AV_NOPTS_VALUE &&
                target_pts != AV_NOPTS_VALUE &&
                reorder_margin >= 0 &&
                target_pts > INT64_MIN + reorder_margin &&
                s->packet->pts < target_pts - reorder_margin) {
                s->codec->skip_frame = AVDISCARD_NONREF;
                if (used_nonref_skip) *used_nonref_skip = 1;
            } else {
                s->codec->skip_frame = AVDISCARD_DEFAULT;
            }
            ret = avcodec_send_packet(s->codec, s->packet);
            av_packet_unref(s->packet);
            break;
        }
        if (ret < 0 && ret != AVERROR_EOF) return ret;
    }
}

int eb_scrubber_decode(EBScrubber *s, int mode, int64_t target_pts, int64_t keyframe_pts,
    int64_t keyframe_dts, int64_t nominal_frame_ticks,
    const _Atomic uint64_t *latest_serial, uint64_t request_serial,
    uint8_t *rgba_out, size_t capacity, int64_t *out_pts) {
    if (!s || !rgba_out || !out_pts) return AVERROR(EINVAL);
    int pre = scrubber_preempted(s, latest_serial, request_serial);
    if (pre < 0) return pre;
    int64_t seek_ts = effective_seek_ts(keyframe_pts, keyframe_dts);

    if (mode == 0) {
        /* Mode 0: Keyframe-only single IDR decode + immediate drain. */
        int ret = scrubber_seek_to(s, seek_ts);
        if (ret < 0) return ret;
        s->codec->skip_frame = AVDISCARD_DEFAULT;
        s->decoder_needs_seek = 1;
        s->current_gop_kf_pts = AV_NOPTS_VALUE;

        int packets_read = 0;
        int got_frame = 0;
        while (packets_read < EB_MAX_SCRUB_PACKETS) {
            pre = scrubber_preempted(s, latest_serial, request_serial);
            if (pre < 0) return pre;
            ret = av_read_frame(s->input.format, s->packet);
            if (ret == AVERROR_EOF) break;
            if (ret < 0) return ret;
            packets_read++;
            if (s->packet->stream_index != s->stream) {
                av_packet_unref(s->packet);
                continue;
            }
            if (!(s->packet->flags & AV_PKT_FLAG_KEY)) {
                av_packet_unref(s->packet);
                continue;
            }
            int is_discard = (s->packet->flags & AV_PKT_FLAG_DISCARD) != 0;
            int64_t pkt_pts = s->packet->pts != AV_NOPTS_VALUE ? s->packet->pts : s->packet->dts;
            if (pkt_pts != AV_NOPTS_VALUE && pkt_pts < keyframe_pts && !is_discard) {
                av_packet_unref(s->packet);
                continue;
            }
            ret = avcodec_send_packet(s->codec, s->packet);
            av_packet_unref(s->packet);
            if (ret < 0 && ret != AVERROR(EAGAIN)) return ret;
            if (is_discard) {
                /* Pre-roll edit-list keyframe: decode forward until first visible frame. */
                int fb_packets = packets_read;
                ret = receive_one_frame(s, s->frame, latest_serial, request_serial,
                    &fb_packets, AV_NOPTS_VALUE, 0, 0, NULL);
                if (ret == 0) {
                    got_frame = 1;
                    break;
                }
                if (ret < 0 && ret != AVERROR_EOF) return ret;
                break;
            }
            ret = avcodec_receive_frame(s->codec, s->frame);
            if (ret == AVERROR(EAGAIN)) {
                /* Immediately drain single IDR without reading the rest of the GOP. */
                ret = avcodec_send_packet(s->codec, NULL);
                if (ret >= 0 || ret == AVERROR_EOF) {
                    ret = avcodec_receive_frame(s->codec, s->frame);
                }
            }
            if (ret == 0) {
                got_frame = 1;
                break;
            }
            if (ret == AVERROR_EOF || ret == AVERROR(EAGAIN)) {
                avcodec_flush_buffers(s->codec);
                continue;
            }
            return ret;
        }
        avcodec_flush_buffers(s->codec);
        s->decoder_needs_seek = 1;
        if (!got_frame) {
            /* Fallback: decode first available frame if stream omitted KEY flags. */
            ret = scrubber_seek_to(s, seek_ts);
            if (ret < 0) return ret;
            int fb_packets = 0;
            ret = receive_one_frame(s, s->frame, latest_serial, request_serial,
                &fb_packets, AV_NOPTS_VALUE, 0, 0, NULL);
            if (ret < 0) return ret;
            avcodec_flush_buffers(s->codec);
            s->decoder_needs_seek = 1;
        }
        int64_t fpts = frame_pts(s->frame);
        *out_pts = fpts != AV_NOPTS_VALUE ? fpts : keyframe_pts;
        return scale_frame_to_rgba(s, s->frame, rgba_out, capacity, 1);
    }

    /* Mode 1: Exact frame <= target_pts with 2-frame lookahead & intra-GOP forward stepping. */
    int64_t reorder_margin = (nominal_frame_ticks > 0 && nominal_frame_ticks <= INT64_MAX / 16)
        ? (nominal_frame_ticks * 16) : 0;

    for (int pass = 0; pass < 2; pass++) {
        int allow_nonref_skip = (pass == 0);
        int used_nonref_skip = 0;
        s->codec->skip_frame = AVDISCARD_DEFAULT;
        int can_step_forward = (pass == 0 &&
            !s->decoder_needs_seek &&
            s->current_gop_kf_pts == keyframe_pts &&
            s->last_decoded_pts != AV_NOPTS_VALUE &&
            target_pts >= s->last_decoded_pts);

        int have_prev = 0;
        int64_t prev_pts = AV_NOPTS_VALUE;
        if (can_step_forward) {
            if (target_pts == s->last_decoded_pts && s->prev_frame->data[0]) {
                *out_pts = s->last_decoded_pts;
                return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
            }
            if (s->prev_frame->data[0]) {
                have_prev = 1;
                prev_pts = s->last_decoded_pts;
            }
        } else {
            int ret = scrubber_seek_to(s, seek_ts);
            if (ret < 0) return ret;
            s->current_gop_kf_pts = keyframe_pts;
            s->decoder_needs_seek = 0;
        }

        int packets_used = 0;
        int frames_decoded = 0;
        int retry_without_skip = 0;

        for (;;) {
            pre = scrubber_preempted(s, latest_serial, request_serial);
            if (pre < 0) return pre;
            if (frames_decoded >= EB_MAX_SCRUB_FRAMES) {
                scrubber_invalidate(s);
                return AVERROR(ERANGE);
            }

            int ret = 0;
            if (s->has_pending) {
                av_frame_unref(s->frame);
                av_frame_move_ref(s->frame, s->pending_frame);
                s->has_pending = 0;
            } else {
                ret = receive_one_frame(s, s->frame, latest_serial, request_serial,
                    &packets_used, target_pts, reorder_margin, allow_nonref_skip,
                    &used_nonref_skip);
            }
            if (ret == AVERROR_EOF) {
                avcodec_flush_buffers(s->codec);
                s->decoder_needs_seek = 1;
                s->has_pending = 0;
                if (allow_nonref_skip && used_nonref_skip &&
                    (!have_prev ||
                     (reorder_margin > 0 && target_pts > INT64_MIN + reorder_margin &&
                      prev_pts < target_pts - reorder_margin))) {
                    retry_without_skip = 1;
                    break;
                }
                if (have_prev) {
                    s->last_decoded_pts = prev_pts;
                    *out_pts = prev_pts;
                    return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
                }
                scrubber_invalidate(s);
                return AVERROR_EOF;
            }
            if (ret < 0) {
                scrubber_invalidate(s);
                return ret;
            }
            frames_decoded++;

            int64_t pts = frame_pts(s->frame);
            if (pts == AV_NOPTS_VALUE) continue;

            if (pts > target_pts) {
                if (allow_nonref_skip && used_nonref_skip &&
                    (!have_prev ||
                     (reorder_margin > 0 && target_pts > INT64_MIN + reorder_margin &&
                      prev_pts < target_pts - reorder_margin))) {
                    retry_without_skip = 1;
                    break;
                }
                if (have_prev) {
                    /* Retain s->frame as lookahead pending_frame for zero-seek +1 stepping. */
                    av_frame_unref(s->pending_frame);
                    av_frame_move_ref(s->pending_frame, s->frame);
                    s->has_pending = 1;
                    s->last_decoded_pts = prev_pts;
                    *out_pts = prev_pts;
                    return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
                } else {
                    /* target_pts < first_pts: clamp to first available frame. */
                    av_frame_unref(s->prev_frame);
                    av_frame_move_ref(s->prev_frame, s->frame);
                    s->last_decoded_pts = pts;
                    *out_pts = pts;
                    return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
                }
            }

            av_frame_unref(s->prev_frame);
            av_frame_move_ref(s->prev_frame, s->frame);
            have_prev = 1;
            prev_pts = pts;
            s->last_decoded_pts = pts;
            if (pts == target_pts) {
                *out_pts = pts;
                return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
            }
        }
        if (!retry_without_skip) break;
    }
    scrubber_invalidate(s);
    return AVERROR_EOF;
}

int eb_scrubber_step_next(EBScrubber *s, int64_t expected_pts,
    const _Atomic uint64_t *latest_serial, uint64_t request_serial,
    uint8_t *rgba_out, size_t capacity, int64_t *out_pts) {
    if (!s || !rgba_out || !out_pts) return AVERROR(EINVAL);
    if (s->decoder_needs_seek || s->last_decoded_pts != expected_pts) return AVERROR(EINVAL);
    int pre = scrubber_preempted(s, latest_serial, request_serial);
    if (pre < 0) return pre;

    s->codec->skip_frame = AVDISCARD_DEFAULT;
    int packets_used = 0;
    int frames_decoded = 0;
    for (;;) {
        if (frames_decoded >= EB_MAX_SCRUB_FRAMES) {
            scrubber_invalidate(s);
            return AVERROR(ERANGE);
        }
        int ret = 0;
        if (s->has_pending) {
            av_frame_unref(s->frame);
            av_frame_move_ref(s->frame, s->pending_frame);
            s->has_pending = 0;
        } else {
            ret = receive_one_frame(s, s->frame, latest_serial, request_serial,
                &packets_used, AV_NOPTS_VALUE, 0, 0, NULL);
            if (ret == AVERROR_EOF) {
                avcodec_flush_buffers(s->codec);
                scrubber_invalidate(s);
                return AVERROR_EOF;
            }
            if (ret < 0) {
                scrubber_invalidate(s);
                return ret;
            }
        }
        frames_decoded++;
        int64_t pts = frame_pts(s->frame);
        if (pts == AV_NOPTS_VALUE) continue;
        av_frame_unref(s->prev_frame);
        av_frame_move_ref(s->prev_frame, s->frame);
        s->last_decoded_pts = pts;
        *out_pts = pts;
        return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
    }
}

int eb_scrubber_step_prev(EBScrubber *s, int64_t current_pts, int64_t prev_keyframe_pts,
    int64_t prev_keyframe_dts, const _Atomic uint64_t *latest_serial, uint64_t request_serial,
    uint8_t *rgba_out, size_t capacity, int64_t *out_pts) {
    if (!s || !rgba_out || !out_pts) return AVERROR(EINVAL);
    int pre = scrubber_preempted(s, latest_serial, request_serial);
    if (pre < 0) return pre;

    int ret = scrubber_seek_to(s, effective_seek_ts(prev_keyframe_pts, prev_keyframe_dts));
    if (ret < 0) return ret;
    s->codec->skip_frame = AVDISCARD_DEFAULT;
    s->current_gop_kf_pts = prev_keyframe_pts;
    s->decoder_needs_seek = 0;

    int have_prev = 0;
    int64_t prev_pts = AV_NOPTS_VALUE;
    int packets_used = 0;
    int frames_decoded = 0;
    for (;;) {
        pre = scrubber_preempted(s, latest_serial, request_serial);
        if (pre < 0) return pre;
        if (frames_decoded >= EB_MAX_SCRUB_FRAMES) {
            scrubber_invalidate(s);
            return AVERROR(ERANGE);
        }

        ret = receive_one_frame(s, s->frame, latest_serial, request_serial,
            &packets_used, AV_NOPTS_VALUE, 0, 0, NULL);
        if (ret == AVERROR_EOF) {
            avcodec_flush_buffers(s->codec);
            s->decoder_needs_seek = 1;
            s->has_pending = 0;
            break;
        }
        if (ret < 0) {
            scrubber_invalidate(s);
            return ret;
        }
        frames_decoded++;

        int64_t pts = frame_pts(s->frame);
        if (pts == AV_NOPTS_VALUE) continue;

        if (pts >= current_pts) {
            if (have_prev) {
                av_frame_unref(s->pending_frame);
                av_frame_move_ref(s->pending_frame, s->frame);
                s->has_pending = 1;
                s->last_decoded_pts = prev_pts;
                *out_pts = prev_pts;
                return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
            } else {
                /* Already at earliest decodable frame. */
                av_frame_unref(s->prev_frame);
                av_frame_move_ref(s->prev_frame, s->frame);
                s->last_decoded_pts = pts;
                *out_pts = pts;
                return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
            }
        }
        av_frame_unref(s->prev_frame);
        av_frame_move_ref(s->prev_frame, s->frame);
        have_prev = 1;
        prev_pts = pts;
    }

    if (have_prev) {
        s->last_decoded_pts = prev_pts;
        *out_pts = prev_pts;
        return scale_frame_to_rgba(s, s->prev_frame, rgba_out, capacity, 0);
    }
    scrubber_invalidate(s);
    return AVERROR_EOF;
}
