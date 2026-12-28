use editbay_media::{Cancellation, NativeAudioReader, SourceFile};
use std::process::Command;
use tempfile::tempdir;

#[test]
fn aac_priming_and_packet_timestamps_do_not_introduce_a_false_sound_gap() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("primed sound.m4a");
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=0.23",
            "-c:a",
            "aac",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cancel = Cancellation::new().unwrap();
    let source = SourceFile::open(&path, &cancel).unwrap();
    let mut reader = NativeAudioReader::open_stream(&source, 0, cancel.clone()).unwrap();
    let mut end = 0;
    while let Some(block) = reader.next_block().unwrap() {
        assert_eq!(block.first_sample, Some(end));
        assert_eq!(block.samples.capacity(), block.samples.len());
        end += block.samples.len() as i64;
    }
    let imported = source
        .ingest("Primed sound".into(), &[0], cancel, |_, _| {})
        .unwrap();
    assert_eq!(imported.source.streams[0].start_tick, 0);
    assert_eq!(imported.source.streams[0].duration_ticks, Some(end as u64));
    assert_eq!(end, 10143);
}

#[test]
fn native_audio_reader_scratch_reuse_survives_eof_seek_multichannel_and_metadata_mutation() {
    let directory = tempdir().unwrap();
    for (filename, codec, layout, seek_tick, bit_exact_after_seek, expr) in [
        (
            "short-primed.m4a",
            "aac",
            "stereo",
            -1024i64,
            false,
            "aevalsrc=0.7*sin(2*PI*311*t)|0.5*cos(2*PI*523*t):s=44100:d=0.27:c=stereo",
        ),
        (
            "short-stereo.wav",
            "pcm_f32le",
            "stereo",
            0i64,
            true,
            "aevalsrc=0.7*sin(2*PI*311*t)|0.5*cos(2*PI*523*t):s=44100:d=0.27:c=stereo",
        ),
        (
            "multich-short.wav",
            "pcm_f32le",
            "5.1",
            0i64,
            true,
            "aevalsrc=0.7*sin(2*PI*137*t)|0.6*cos(2*PI*263*t)|0.3*sin(2*PI*701*t)|0.1*cos(2*PI*67*t)|0.25*sin(2*PI*997*t)|0.35*cos(2*PI*1103*t):s=48000:d=0.29:c=5.1",
        ),
    ] {
        let path = directory.path().join(filename);
        let output = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", expr, "-c:a", codec])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{layout} {codec}: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let cancel = Cancellation::new().unwrap();
        let source = SourceFile::open(&path, &cancel).unwrap();
        let mut reader = NativeAudioReader::open_stream(&source, 0, cancel.clone()).unwrap();
        let mut first_pass = Vec::new();
        let mut first_starts = Vec::new();
        while let Some(block) = reader.next_block().unwrap() {
            assert_eq!(block.samples.capacity(), block.samples.len());
            first_starts.push(block.first_sample);
            first_pass.extend_from_slice(&block.samples);
        }
        assert!(
            first_starts.len() >= 2,
            "{filename}: expected multiple blocks"
        );
        assert!(!first_pass.is_empty());
        // Repeated reads past EOF stay Ok(None).
        assert!(reader.next_block().unwrap().is_none());
        assert!(reader.next_block().unwrap().is_none());

        // Independent reader pass matches bit-for-bit.
        let mut fresh = NativeAudioReader::open_stream(&source, 0, cancel).unwrap();
        let mut fresh_pass = Vec::new();
        while let Some(block) = fresh.next_block().unwrap() {
            assert_eq!(block.samples.capacity(), block.samples.len());
            fresh_pass.extend_from_slice(&block.samples);
        }
        assert_eq!(fresh_pass.len(), first_pass.len());
        assert!(
            fresh_pass
                .iter()
                .zip(&first_pass)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "{filename}: fresh reader pass diverged"
        );

        let check_pass = |label: &str, samples: &[f32], starts: &[Option<i64>]| {
            assert_eq!(samples.len(), first_pass.len(), "{filename}: {label} len");
            assert_eq!(
                starts,
                first_starts.as_slice(),
                "{filename}: {label} starts"
            );
            if bit_exact_after_seek {
                assert!(
                    samples
                        .iter()
                        .zip(&first_pass)
                        .all(|(a, b)| a.to_bits() == b.to_bits()),
                    "{filename}: {label} diverged"
                );
            } else {
                // AAC PNS PRNG state persists across avcodec_flush_buffers, so exact bits
                // can drift slightly on noise-substituted bands after seek; check tight envelope.
                let max_err = samples
                    .iter()
                    .zip(&first_pass)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0f32, f32::max);
                assert!(max_err <= 0.01, "{filename}: {label} max_err={max_err}");
            }
        };

        // Seek back to start after EOF and confirm consistent PCM without stale tail leakage.
        reader.seek(seek_tick).unwrap();
        let mut after_eof_seek = Vec::new();
        let mut after_eof_starts = Vec::new();
        while let Some(block) = reader.next_block().unwrap() {
            assert_eq!(block.samples.capacity(), block.samples.len());
            after_eof_starts.push(block.first_sample);
            after_eof_seek.extend_from_slice(&block.samples);
        }
        check_pass("post-EOF seek", &after_eof_seek, &after_eof_starts);

        // Read one block, seek mid-stream, and mutate public metadata fields to verify
        // scratch sizing and tolerance stay immune to pub field mutation.
        reader.seek(seek_tick).unwrap();
        assert!(reader.next_block().unwrap().is_some());
        reader.info.channels = -1;
        reader.info.sample_rate = -1;
        reader.time_base.denominator = 0;
        reader.seek(seek_tick).unwrap();
        let mut after_mutated_seek = Vec::new();
        let mut after_mutated_starts = Vec::new();
        while let Some(block) = reader.next_block().unwrap() {
            assert_eq!(block.samples.capacity(), block.samples.len());
            after_mutated_starts.push(block.first_sample);
            after_mutated_seek.extend_from_slice(&block.samples);
        }
        check_pass(
            "mid-stream mutated seek",
            &after_mutated_seek,
            &after_mutated_starts,
        );
    }
}
