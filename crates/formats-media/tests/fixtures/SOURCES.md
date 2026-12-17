# Fixture sources

All files here were generated on the development machine with FFmpeg 7 (`/opt/homebrew/bin/ffmpeg`) from FFmpeg's
synthetic `lavfi` sources (`sine=frequency=440`, `testsrc=size=64x48`). They contain no third-party content; they are
this project's own output under the repository licence. No file was downloaded.

| file | command (abridged) |
|---|---|
| tone.aiff | `-f lavfi -i sine=...:sample_rate=8000:duration=1 -ac 1 -c:a pcm_s16be -metadata title="Sine AIFF"` |
| tone.aifc | same source, `-c:a pcm_f32be -f aiff` (AIFF-C `fl32`) |
| tone.caf | same source, `-c:a pcm_s16le` |
| tone.opus | 48 kHz sine, `-c:a libopus -b:a 16k -metadata title="Sine Opus"` |
| tone.oga | `-ac 2 -c:a vorbis -strict -2` |
| tone.wma | `-c:a wmav2 -b:a 32k -metadata title=... author=theuth` |
| book.m4b | sine + FFMETADATA chapters (Part One 0-0.5 s, Part Two 0.5-1 s), `-c:a aac -f ipod` |
| clip.mkv / clip_subs.mkv | `testsrc` 64x48 10 fps + sine, `-c:v mjpeg -c:a pcm_s16le`, chapters; `_subs` adds an SRT track (`language=eng`) |
| clip.avi | `testsrc` + sine, `-c:v mjpeg -c:a pcm_s16le -metadata title="Test AVI"` |
| clip.wmv | `testsrc` + sine, `-c:v wmv2 -c:a wmav2 -metadata title="Test WMV" author=theuth` |
| cover.m4a | 0.5 s sine AAC + a 32x32 `testsrc` JPEG as `attached_pic` |
| cover.mkv | 0.5 s sine PCM + the same JPEG as a Matroska attachment `cover.jpg` (`image/jpeg`) |

MIDI and subtitle fixtures are written by the tests themselves (`midly` writer; literal SRT text).
