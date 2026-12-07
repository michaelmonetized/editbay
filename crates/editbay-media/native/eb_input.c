#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include "eb_input.h"

_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "Cancellation requires lock-free integer atomics");

EBCancel *eb_cancel_create(void) {
    EBCancel *cancel = calloc(1, sizeof(*cancel));
    if (cancel) atomic_init(&cancel->requested, 0);
    return cancel;
}

void eb_cancel_destroy(EBCancel *cancel) { free(cancel); }
void eb_cancel_request(EBCancel *cancel) { atomic_store(&cancel->requested, 1); }
int eb_cancelled(EBCancel *cancel) { return cancel ? atomic_load(&cancel->requested) : 0; }

int eb_input_interrupted(void *opaque) {
    EBInput *input = opaque;
    return eb_cancelled(input->cancel);
}

static int read_bytes(void *opaque, uint8_t *bytes, int length) {
    EBInput *input = opaque;
    if (length <= 0) return AVERROR(EINVAL);
    if (eb_input_interrupted(input)) return AVERROR_EXIT;
    ssize_t count;
    do { count = pread(input->descriptor, bytes, (size_t)length, input->position); }
    while (count < 0 && errno == EINTR && !eb_input_interrupted(input));
    if (count < 0) {
        return (errno == EINTR && eb_input_interrupted(input)) ? AVERROR_EXIT : AVERROR(errno);
    }
    if (!count) return AVERROR_EOF;
    if (input->position > INT64_MAX - count) return AVERROR(EOVERFLOW);
    input->position += count;
    return (int)count;
}

static int64_t seek_input(void *opaque, int64_t offset, int whence) {
    EBInput *input = opaque;
    if (eb_input_interrupted(input)) return AVERROR_EXIT;
    if (whence == AVSEEK_SIZE) {
        struct stat info;
        if (fstat(input->descriptor, &info)) return AVERROR(errno);
        input->file_size = info.st_size;
        return input->file_size;
    }
    whence &= ~AVSEEK_FORCE;
    int64_t base = -1;
    if (whence == SEEK_SET) {
        base = 0;
    } else if (whence == SEEK_CUR) {
        base = input->position;
    } else if (whence == SEEK_END) {
        struct stat info;
        if (fstat(input->descriptor, &info)) return AVERROR(errno);
        input->file_size = info.st_size;
        base = input->file_size;
    }
    if (base < 0 || (offset > 0 && base > INT64_MAX - offset) ||
        (offset < 0 && offset < -base)) return AVERROR(EINVAL);
    input->position = base + offset;
    return input->position;
}

static int reject_secondary(AVFormatContext *context, AVIOContext **io,
    const char *url, int flags, AVDictionary **options) {
    (void)context; (void)io; (void)url; (void)flags; (void)options;
    return AVERROR(EACCES);
}

void eb_input_close(EBInput *input) {
    if (!input) return;
    avformat_close_input(&input->format);
    if (input->io) {
        av_freep(&input->io->buffer);
        avio_context_free(&input->io);
    }
    if (input->descriptor >= 0) {
        if (input->fadvise_dontneed_on_close) {
            (void)posix_fadvise(input->descriptor, 0, 0, POSIX_FADV_DONTNEED);
        }
        close(input->descriptor);
        input->descriptor = -1;
    }
}

int eb_input_open_opts(EBInput *input, int descriptor, const char *label,
    EBCancel *cancel, const EBInputOptions *opts) {
    struct stat info;
    memset(input, 0, sizeof(*input));
    input->descriptor = -1;
    input->cancel = cancel;
    if (eb_cancelled(cancel)) return AVERROR_EXIT;
    if (fstat(descriptor, &info) || !S_ISREG(info.st_mode)) return AVERROR(EINVAL);
    input->file_size = info.st_size;
    input->descriptor = fcntl(descriptor, F_DUPFD_CLOEXEC, 0);
    if (input->descriptor < 0) return AVERROR(errno);

    size_t buf_bytes = (opts && opts->avio_buffer_bytes >= 4096 && opts->avio_buffer_bytes <= 1024 * 1024)
        ? opts->avio_buffer_bytes : 32768;
    unsigned int max_index = (opts && opts->max_index_size <= 128u * 1024u * 1024u)
        ? opts->max_index_size : (16u * 1024u * 1024u);
    if (opts && opts->fadvise_sequential) {
        (void)posix_fadvise(input->descriptor, 0, 0, POSIX_FADV_SEQUENTIAL);
    }
    input->fadvise_dontneed_on_close = opts ? opts->fadvise_dontneed_on_close : 0;

    int ret = AVERROR(ENOMEM);
    input->format = avformat_alloc_context();
    if (!input->format) goto fail;
    unsigned char *buffer = av_malloc(buf_bytes);
    if (!buffer) goto fail;
    input->io = avio_alloc_context(buffer, (int)buf_bytes, 0, input, read_bytes, NULL, seek_input);
    if (!input->io) { av_free(buffer); goto fail; }
    input->format->pb = input->io;
    input->format->flags |= AVFMT_FLAG_CUSTOM_IO;
    input->format->opaque = input;
    input->format->io_open = reject_secondary;
    input->format->interrupt_callback = (AVIOInterruptCB){eb_input_interrupted, input};
    input->format->max_streams = 256;
    input->format->max_index_size = max_index;
    input->format->probesize = 8 * 1024 * 1024;
    input->format->max_analyze_duration = 5 * AV_TIME_BASE;

    AVDictionary *options = NULL;
    if (av_dict_set(&options, "protocol_whitelist", "file", 0) < 0 ||
        av_dict_set(&options, "format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,mxf,mpegts,mpeg,mp3,wav,flac,ogg,aac,aiff,image2pipe,png_pipe,jpeg_pipe,tiff_pipe,webp_pipe,exr_pipe,bmp_pipe,gif",
            0) < 0) {
        av_dict_free(&options);
        ret = AVERROR(ENOMEM);
        goto fail;
    }
    ret = avformat_open_input(&input->format, label, NULL, &options);
    av_dict_free(&options);
    if (ret < 0) goto fail;
    if (input->format->iformat->flags & AVFMT_NOFILE) {
        ret = AVERROR(EACCES);
        goto fail;
    }

    unsigned int count = input->format->nb_streams;
    AVDictionary **decode_options = av_calloc(count ? count : 1, sizeof(*decode_options));
    if (!decode_options) {
        ret = AVERROR(ENOMEM);
        goto fail;
    }
    for (unsigned int i = 0; i < count; i++) {
        if (av_dict_set(&decode_options[i], "max_pixels", "67108864", 0) < 0 ||
            av_dict_set(&decode_options[i], "threads", "2", 0) < 0) {
            for (unsigned int j = 0; j <= i; j++) av_dict_free(&decode_options[j]);
            av_free(decode_options);
            ret = AVERROR(ENOMEM);
            goto fail;
        }
    }
    ret = avformat_find_stream_info(input->format, decode_options);
    for (unsigned int i = 0; i < count; i++) av_dict_free(&decode_options[i]);
    av_free(decode_options);
    if (ret < 0) goto fail;
    return ret;

fail:
    eb_input_close(input);
    return ret;
}

int eb_input_open(EBInput *input, int descriptor, const char *label, EBCancel *cancel) {
    return eb_input_open_opts(input, descriptor, label, cancel, NULL);
}
