# Editor features

Open **Editor → Workbench** to assemble footage. Open **Editor → Wiki** for searchable instructions that work offline.

| Priority | Task | Available controls |
| --- | --- | --- |
| 1 | Start and return to an edit | Create, open, save and Save As an editable `.cvproj`. After an unexpected exit, recover the last applied edits in the Workbench and save a named copy. Source files stay separate and can be relinked when moved. |
| 2 | Bring in footage and sound | Import or drop multiple videos, still images and audio files. The Media Bin shows file type and duration. Reuse one file at different places in the same cut. |
| 3 | Build the picture sequence | Move a shot or its duplicate directly to the beginning or end, drag trim handles, set an inclusive Source In and exclusive Source Out in seconds or project frames, split at the playhead, duplicate and remove. Removing a shot closes its gap. |
| 4 | Check a cut | Play or pause the composed edit, scrub, step one project frame in either direction and drag the divider to enlarge the preview alongside the Inspector. For a portrait edit, expand the monitor and choose Focus Preview to use the full height for playback. Click the clock for an exact time, a one-based frame such as `#48`, Last frame or End. Use the timeline item picker for an item too short to click. For mixed frame rates, see the frame-accuracy note below. |
| 5 | Mix the soundtrack | Layer voice, music and effects over the video's original audio. Choose the displayed playhead time or project start when adding a sound. Double-click a sound to enlarge its waveform, mark an accent on a project frame, then jump to that cue from the timeline ruler. Place, trim and adjust each occurrence independently. Set fades in seconds, or overlap the fade-out of one sound with the fade-in of the next for a crossfade. |
| 6 | Deliver a watchable file | Choose a landscape, portrait, square or custom canvas, or match an imported picture’s dimensions. Set the frame rate separately to 24, 25, 30 or 60 fps. Export a native H.264 MP4 with AAC audio. Progress and Cancel remain available during an export. Open the output folder when it finishes. |
| 7 | Revise or hand off an edit | Undo and redo, save a named revision and reopen it. Use **Project → Collect Portable Project…** to copy the current edit and the entire Media Bin into a new folder. Move the whole folder to keep its media links working. |
| 8 | Work on a long timeline | Zoom around the playhead, pan, fit the full sequence and navigate directly by time or item. |
| 9 | Add readable text | Insert and edit title and color cards, or place a sized title over moving footage at the top, center or bottom. Adjust each title’s scale and backing padding, or remove its backing to leave the picture visible around the letters. See how the words wrap on the picture as you type. Add timed captions, jump to cue boundaries on their timeline lane and double-click to edit. Import or export UTF-8 SubRip subtitles, read bilingual cues under the monitor and choose Standard or Large for burned-in captions. Caption size, top or bottom placement and distance from the frame edge carry through to the preview and MP4. Title overlays stay out of the subtitle file. |
| 10 | Reframe pictures | Rotate or mirror a video or still. Use Fit for the whole picture or Fill to cover the canvas, then move the crop toward the subject. Timing, Framing and Camera audio sections keep the main adjustments within reach. Each shot keeps its own settings. |

### Compare two music mixes

1. Save the current edit with **Project → Save Project As…**. For example, name it `Tutorial - original.cvproj`.
2. Put the playhead over the narration and choose **Project → Compare Music Gain…**. Choose the music occurrence if you used the same bed more than once. **Play Original** and **Play Alternate** repeat the same passage. In the tested release it is up to five seconds long.
3. Choose **Keep Original** or **Use Alternate**. To retain both mixes, choose **Save Project As…** again and give the revision a different filename. Open each project and export it to a separate MP4 if you want two shareable movies.

### Frame accuracy when source and delivery rates differ

In a 24 fps portrait edit with 25 fps source footage, independent decoding found that 90 of the 222 moving pictures in the MP4 came from the adjacent source frame. This matters for edits timed to a counter, a scoreboard change or a short cue. Compare the critical frame with the original footage and with the finished MP4. [Independent frame checks](editor-review-results.md)

The editing challenges cover different outcomes, from removing one numbered frame to handing a portable revision to a second editor. [Independent editing challenges](editor-challenges.md)
