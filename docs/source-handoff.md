# Stone's Windows rewrite source handoff

This branch preserves the work in progress after rust-rewrite commit de7371500ede31aa5e217ec84286f50de778a2c9. The changes were checked against the source manifests. They still require a Windows build and native acceptance. The portable GUI previously tested on this machine was built from d562148.

## What to verify

- Run workspace regression tests in an isolated Windows profile. Test the new compact controls at multiple window sizes and zoom levels, including the landscape preview, gain comparison, caption export and repeated timeline items.
- Compare paused pictures, overlapping playback windows and final exports against the originals in the 25-to-24 fps scoreboard edit. Check off-grid splits, long fractional-rate inputs and audio alignment. The mixed-input change handles a supported shot alongside an untransformed flat AVC fallback at an exact-grid cut. Other mixed inputs can still use native project-wide fallback. Use scripts/check-scoreboard-cadence.py and scripts/check-mixed-input-scoreboard.py as independent development checks.
- Listen to the short and maximum-length music comparison passages. Check loop periods, fades, audio-device changes, cancellation, project reload and ordinary audio/video sync.
- Test a queued cut that crosses a file boundary. Keep, move or expire source files while the job is queued and while it renders. Test canceled jobs, an empty section inside an encoder stall, a partially overlapping unavailable source, low disk space, a filename collision and timezone reindexing.
- Rerun independent usability reviews against the new executable. The previous release received scores from 88 to 100 across the documented challenges.

## Recording evidence

The tested recorder saved an exact four-second clip across its default one-hour file boundary. Independent decoding recovered all 80 expected pictures and contiguous audio timestamps. A separate real-time endurance run reached 17 hours 42 minutes, retained ten minutes of ordinary history at its last sample, and reported zero drops. The run ended during project removal before a 24-hour result was available. These results apply to the earlier recorder.

The color profile probe in crates/media/tests/color_profile_probe.rs is an opt-in diagnostic from the original working tree. Recordings, chat transcripts, profiles and build caches are local data.
