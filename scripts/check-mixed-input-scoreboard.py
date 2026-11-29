"""Independent FFmpeg verifier for render_scoreboard_with_legacy_fallback_artifacts."""
import argparse
import importlib.util
from hashlib import sha256
from pathlib import Path
import sys

LEGACY_SHA256 = "a77019db75f0876d60136c1537559b45d2a9b234971c0bea17134984c8c5ba12"
CHECKER_SHA256 = "0e8a01050cac483731e2c2347c1dc274ceaf356469a4defc8a832b090fa6b7cd"


def load_checker(path):
    if sha256(path.read_bytes()).hexdigest() != CHECKER_SHA256:
        raise ValueError("Use the exact scoreboard checker from de73715")
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("scoreboard", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def compare_pictures(label, actual, expected):
    if len(actual) != len(expected):
        raise ValueError(f"{label}: mismatched number of legacy pictures")
    # Independent encodes may vary in reconstructed luma. Compare the
    # native-only control after the same still-to-video transition.
    distances = [sum(abs(a - b) for a, b in zip(left[::4], right[::4], strict=True))
                 / len(left[::4]) for left, right in zip(actual, expected, strict=True)]
    if max(distances) > 6:
        raise ValueError(f"{label}: native fallback picture difference {max(distances):.2f}")
    print(f"{label}: {len(distances)} legacy pictures, largest mean luma difference {max(distances):.2f}")


def verify(ffmpeg, inputs, path, checker):
    counter = checker.counter_signatures(checker.gray_frames(ffmpeg, inputs / "Frame counter.mp4", 100))
    court = checker.pcm(ffmpeg, inputs / "Court wide.mp4")
    lead = 15_000_000
    clips = (("mixed-export.mp4", 0, 336), ("mixed-early.mp4", 120, 165),
             ("mixed-crossing.mp4", 239, 324))
    reference = checker.gray_frames(ffmpeg, path / "native-control.mp4", 78, checker.VIDEO_CROP)[42:]
    for name, start, end in clips:
        movie = path / name
        checker.frame_times(ffmpeg, movie, end - start, 24)
        frames = checker.gray_frames(ffmpeg, movie, end - start, checker.VIDEO_CROP)
        before = min(end, 300) - start
        differences = checker.mismatches(frames[:before], start, lead, counter)
        checker.require(not differences, f"{name}: scoreboard cadence errors {differences[:12]}")
        if end > 300:
            compare_pictures(name, frames[before:], reference[:end - 300])

    checker.verify_audio(ffmpeg, path / "mixed-export.mp4", court, lead)
    checker.verify_midshot_proxy_audio(path / "mixed-early.mp4", court,
                                      checker.pcm(ffmpeg, path / "mixed-early.mp4"))

    native_audio = checker.pcm(ffmpeg, path / "native-control.mp4")
    samples_per_frame = checker.AUDIO_RATE // checker.RATE
    for name, seam in (("mixed-export.mp4", 300), ("mixed-crossing.mp4", 61)):
        actual = checker.pcm(ffmpeg, path / name)
        correlations = [checker.cue_correlation(name, native_audio, actual,
                                                (42 + frame) * samples_per_frame,
                                                (seam + frame) * samples_per_frame,
                                                checker.AUDIO_RATE // 20)
                        for frame in (4, 9, 15)]
        checker.require(min(correlations) > 0.95, f"{name}: legacy embedded audio {correlations}")
        print(f"{name}: legacy native audio correlations {correlations}")

    paused = checker.gray_frames(ffmpeg, path / "mixed-paused-%d.png", 288,
                                 checker.PAUSED_CROP, first_number=36)
    differences = checker.mismatches(paused[:222], 36, lead, counter)
    checker.require(not differences, f"Paused scoreboard cadence errors {differences[:12]}")
    legacy = checker.gray_frames(ffmpeg, path / "native-paused-%d.png", 24,
                                 checker.PAUSED_CROP, first_number=42)
    compare_pictures("Paused legacy", paused[300 - 36:], legacy)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("ffmpeg", "inputs", "legacy", "checker", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    if sha256(args.legacy.read_bytes()).hexdigest() != LEGACY_SHA256:
        raise ValueError("Use the reviewed synthetic legacy-bframes-20261128/source.mp4")
    verify(args.ffmpeg, args.inputs, args.output, load_checker(args.checker))


if __name__ == "__main__":
    main()
