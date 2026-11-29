from __future__ import annotations

import argparse
from array import array
from math import sqrt
from pathlib import Path
import re
import subprocess
import sys

S = 10_000_000
RATE = 24
AUDIO_RATE = 48_000
PIXELS = 320 * 192
DIGITS = (0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x07, 0x7F, 0x6F)
SEGMENTS = ((2, 0), (4, 2), (4, 6), (2, 8), (0, 6), (0, 2), (2, 4))
VIDEO_CROP = "crop=1080:648:0:636,"
PAUSED_CROP = "crop=360:216:0:212,"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(ffmpeg, *args):
    return subprocess.run(
        [ffmpeg, "-hide_banner", "-nostdin", *args],
        check=True, capture_output=True,
    )


def frame_times(ffmpeg, path, count, fps):
    log = run(ffmpeg, "-i", path, "-map", "0:v:0", "-vf", "showinfo",
              "-fps_mode", "passthrough", "-f", "null", "-").stderr.decode(errors="replace")
    time_base = re.search(r"config in time_base: (\d+)/(\d+)", log)
    require(time_base, f"{path}: FFmpeg did not report a video time base")
    num, den = map(int, time_base.groups())
    stamps = [int(stamp) for stamp in re.findall(r"\bn:\s*\d+ pts:\s*(-?\d+)", log)]
    require(len(stamps) == count, f"{path}: expected {count} pictures, decoded {len(stamps)}")
    require(all(pts * num * fps == index * den for index, pts in enumerate(stamps)),
            f"{path}: video is outside the expected {fps} fps presentation grid")


def gray_frames(ffmpeg, path, count, crop="", first_number=None):
    sequence_args = [] if first_number is None else ["-start_number", str(first_number)]
    pixels = run(ffmpeg, "-loglevel", "error", *sequence_args, "-i", path, "-map", "0:v:0",
                 "-vf", crop + "scale=320:192,format=gray",
                 "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1").stdout
    require(len(pixels) == count * PIXELS,
            f"{path}: expected {count} complete grayscale frames, got {len(pixels)} bytes")
    data = memoryview(pixels)
    return [data[i:i + PIXELS] for i in range(0, len(data), PIXELS)]


def court_number(gray):
    result = 0
    for digit in range(3):
        mask = sum((gray[(8 + y * 2) * 320 + 255 + (digit * 7 + x) * 2] > 140) << bit
                   for bit, (x, y) in enumerate(SEGMENTS))
        if mask not in DIGITS:
            return None
        result = result * 10 + DIGITS.index(mask)
    return result


def counter_signatures(frames):
    offsets = []
    for i, values in enumerate(zip(*frames, strict=True)):
        low, high = min(values), max(values)
        if high - low > 60 and low < 135 < high:
            offsets.append(i)
    signatures = [{i for i, off in enumerate(offsets) if frame[off] > 135} for frame in frames]
    require(len({frozenset(sample) for sample in signatures}) == 100,
            "Frame counter.mp4 must have 100 independently distinguishable pictures")
    return offsets, signatures


def expected(frame, lead):
    tick = (frame * S + RATE // 2) // RATE
    if tick < lead:
        return "still", None
    if tick < lead + 52_500_000:
        return "court", (12_500_000 + tick - lead) // 400_000
    if tick < lead + 92_500_000:
        return "counter", (tick - lead - 52_500_000) // 400_000
    return "still", None


def mismatches(frames, start, lead, counter):
    offsets, signatures = counter
    result = []
    for frame, gray in enumerate(frames, start):
        kind, wanted = expected(frame, lead)
        if kind == "counter":
            query = {i for i, off in enumerate(offsets) if gray[off] > 135}
            scores = sorted((len(query ^ sample), num) for num, sample in enumerate(signatures))
            require(scores[0][0] < scores[1][0], f"Project frame {frame + 1}: ambiguous counter")
            actual = scores[0][1]
        else:
            actual = court_number(gray)
        if actual != wanted:
            result.append((frame + 1, actual, wanted))
    return result


def verify_video(ffmpeg, path, count, start, lead, counter, expected_errors=0):
    frame_times(ffmpeg, path, count, RATE)
    differences = mismatches(gray_frames(ffmpeg, path, count, VIDEO_CROP), start, lead, counter)
    require(len(differences) == expected_errors,
            f"{path}: {len(differences)} frame mismatches, expected {expected_errors}: {differences[:12]}")
    print(f"{path.name}: verified {count} pictures, {len(differences)} mismatches")


def pcm(ffmpeg, path):
    samples = array("f")
    samples.frombytes(run(ffmpeg, "-loglevel", "error", "-i", path, "-map", "0:a:0",
                          "-ac", "1", "-ar", str(AUDIO_RATE), "-f", "f32le", "pipe:1").stdout)
    if sys.byteorder != "little":
        samples.byteswap()
    return samples


def cue_correlation(path, source, output, source_at, output_at, window):
    reference = source[source_at:source_at + window:8]
    sample = output[output_at:output_at + window:8]
    require(len(reference) == len(sample) == window // 8, f"{path}: incomplete camera cue")
    energy = sum(value * value for value in reference) * sum(value * value for value in sample)
    return sum(a * b for a, b in zip(reference, sample, strict=True)) / sqrt(energy) if energy else 0


def verify_audio(ffmpeg, path, source, lead):
    output = pcm(ffmpeg, path)
    window = AUDIO_RATE // 20
    src = 5 * AUDIO_RATE // 4
    out = round(lead * AUDIO_RATE / S)
    # Check four 50 ms windows with the most energy, aligned at the original
    # continuous trim and delay. A windowed comparison tolerates AAC re-encoding.
    active = sorted((sum(v * v for v in source[src + at:src + at + window]), at)
                    for at in range(0, 103 * window, window))[-4:]
    correlations = [cue_correlation(path, source, output, src + at, out + at, window)
                    for _, at in active]
    require(min(correlations) > 0.95, f"{path}: camera audio correlation {correlations}")
    print(f"{path.name}: camera audio correlations at the original timeline delay: {correlations}")


def verify_midshot_proxy_audio(path, source, proxy):
    # The proxy begins at project 5.0 s in a shot that starts at 1.5 s
    # with Source In at 1.25 s. The 5.60 s and 5.65 s source cues should
    # appear at proxy-local 0.850 s and 0.900 s.
    source_start = 475 * AUDIO_RATE // 100
    camera_cues = [centiseconds * AUDIO_RATE // 100 for centiseconds in (560, 565)]
    window = AUDIO_RATE // 20
    correlations = [cue_correlation(path, source, proxy, cue, cue - source_start, window)
                    for cue in camera_cues]
    require(min(correlations) > 0.95, f"{path}: mid-shot camera audio correlations {correlations}")
    print(f"{path.name}: camera audio correlations at proxy-local 0.850 s and 0.900 s: {correlations}")


def verify_export(ffmpeg, path, lead, counter, source_audio, expected_errors=0):
    verify_video(ffmpeg, path, 300, 0, lead, counter, expected_errors)
    verify_audio(ffmpeg, path, source_audio, lead)


def main():
    parser = argparse.ArgumentParser(
        description="Independently verify the four-shot ClipVault scoreboard fixture.",
        epilog="Generate the synthetic kit with scripts/make-editor-inputs.ps1. Pass a saved GUI export "
               "with --movie, or verify the native artifact suite by setting CLIPVAULT_EDITOR_INPUTS and "
               "running the ignored render_scoreboard_cadence_acceptance_artifacts test. Use the output "
               "directory printed by the test as candidate.",
    )
    parser.add_argument("--ffmpeg", type=Path, required=True, help="path to a local FFmpeg executable")
    parser.add_argument("--inputs", type=Path, required=True, help="generated synthetic input directory")
    parser.add_argument("--movie", type=Path, help="single GUI export of the four-shot fixture, expecting zero mismatches")
    parser.add_argument("--reviewed-export", type=Path, help="exact historical export control, expecting 90 known mismatches")
    parser.add_argument("candidate", nargs="?", type=Path, help="output directory for the opt-in native artifact suite")
    args = parser.parse_args()
    if not (args.movie or args.reviewed_export or args.candidate):
        parser.error("choose --movie, --reviewed-export, or a native candidate directory")
    try:
        ffmpeg = args.ffmpeg.resolve(strict=True)
        inputs = args.inputs.resolve(strict=True)
        candidate = args.candidate.resolve(strict=True) if args.candidate else None
        require(ffmpeg.is_file(), f"{ffmpeg}: expected an FFmpeg executable file")
        require(inputs.is_dir(), f"{inputs}: expected a synthetic input directory")
        if candidate is not None:
            require(candidate.is_dir(), f"{candidate}: expected a native candidate output directory")
        court = inputs / "Court wide.mp4"
        counter_path = inputs / "Frame counter.mp4"
        frame_times(ffmpeg, court, 300, 25)
        frame_times(ffmpeg, counter_path, 100, 25)
        require([court_number(frame) for frame in gray_frames(ffmpeg, court, 300)] == list(range(300)),
                f"{court}: source numbering is missing or out of order")
        counter = counter_signatures(gray_frames(ffmpeg, counter_path, 100))
        source_audio = pcm(ffmpeg, court)
        base_lead = 15_000_000
        if args.reviewed_export:
            verify_export(ffmpeg, args.reviewed_export, base_lead, counter, source_audio, expected_errors=90)
        if args.movie:
            verify_export(ffmpeg, args.movie, base_lead, counter, source_audio)
        if candidate is not None:
            verify_export(ffmpeg, candidate / "scoreboard.mp4", base_lead, counter, source_audio)
            paused = gray_frames(ffmpeg, candidate / "paused-%d.png", 222, PAUSED_CROP, first_number=36)
            differences = mismatches(paused, 36, base_lead, counter)
            require(not differences, f"Paused pictures: {len(differences)} mismatches: {differences[:12]}")
            print("Paused pictures: verified all 222 motion frames")
            for first, end in ((33, 63), (120, 165), (210, 240), (237, 264)):
                verify_video(ffmpeg, candidate / f"proxy-{first}.mp4", end - first, first, base_lead, counter)
            proxy = candidate / "proxy-120.mp4"
            verify_midshot_proxy_audio(proxy, source_audio, pcm(ffmpeg, proxy))
            for name in ("off-grid.mp4", "off-grid-split.mp4"):
                verify_export(ffmpeg, candidate / name, base_lead + 170_000, counter, source_audio)
    except subprocess.CalledProcessError as failure:
        parser.exit(1, f"FFmpeg exited with {failure.returncode}: {failure.stderr.decode(errors='replace')}\n")
    except (OSError, ValueError) as failure:
        parser.exit(1, f"{failure}\n")


if __name__ == "__main__":
    main()
