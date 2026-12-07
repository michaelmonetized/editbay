#ifndef EDITBAY_INPUT_H
#define EDITBAY_INPUT_H

#include <stddef.h>
#include <stdint.h>
#include <stdatomic.h>
#include <libavformat/avformat.h>

typedef struct EBCancel {
    atomic_int requested;
} EBCancel;

EBCancel *eb_cancel_create(void);
void eb_cancel_destroy(EBCancel *cancel);
void eb_cancel_request(EBCancel *cancel);
int eb_cancelled(EBCancel *cancel);

typedef struct {
    size_t avio_buffer_bytes;
    unsigned int max_index_size;
    int fadvise_sequential;
    int fadvise_dontneed_on_close;
} EBInputOptions;

typedef struct {
    AVFormatContext *format;
    AVIOContext *io;
    int descriptor;
    int64_t position;
    int64_t file_size;
    EBCancel *cancel;
    int fadvise_dontneed_on_close;
} EBInput;

int eb_input_interrupted(void *opaque);
int eb_input_open(EBInput *input, int descriptor, const char *label, EBCancel *cancel);
int eb_input_open_opts(EBInput *input, int descriptor, const char *label,
    EBCancel *cancel, const EBInputOptions *opts);
void eb_input_close(EBInput *input);

#endif
