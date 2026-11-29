//! Searchable, offline help for the multi-source Editor.
use crate::theme;
use eframe::egui::{self, RichText, Ui};

#[derive(Default)]
pub(crate) struct Wiki {
    query: String,
    topic: usize,
    section: Option<&'static str>,
    last_search: Option<(String, Option<&'static str>)>,
    results: Vec<(usize, usize)>,
    matching_titles: usize,
    show_related: bool,
    last_article: Option<usize>,
    linked_topic: Option<usize>,
}

const CAPTION_GUIDE: &str = "Add timed captions or import subtitles";

impl Wiki {
    pub(super) fn open_caption_guide(&mut self) {
        self.query = CAPTION_GUIDE.into();
        self.section = None;
        self.last_search = None;
    }
}

const BEAT_CUT: &str = "Cut to a title on a beat or crossfade two sounds";
const MUSIC_CUE: &str = "Find a music accent and mark a cue";
const TITLE_OVERLAY: &str = "Overlay a title on footage or a still";

fn related_guides(title: &str) -> &'static [&'static str] {
    match title {
        BEAT_CUT => &[MUSIC_CUE, TITLE_OVERLAY],
        MUSIC_CUE => &[BEAT_CUT, TITLE_OVERLAY],
        TITLE_OVERLAY => &[MUSIC_CUE, BEAT_CUT],
        "Make a portrait or square montage" => &["Go to an exact frame", "Set a custom canvas size"],
        "Go to an exact frame" => &["Make a portrait or square montage", "Cut a highlight and its replay"],
        "Mix narration and music" => &["Export a second version", "Place repeated sound effects"],
        "Export a second version" => &["Mix narration and music", "Save, reopen and move a project"],
        "Place repeated sound effects" => &["Set the duration of a still image", "Mix narration and music"],
        "Cut a highlight and its replay" => &[
            "Set a custom canvas size", "Make a portrait or square montage",
            "Keep or mute the original camera audio", "Save, reopen and move a project",
        ],
        _ => &[],
    }
}

struct Guide {
    section: &'static str,
    title: &'static str,
    terms: &'static str,
    intro: &'static str,
    steps: &'static [&'static str],
}

const GUIDES: &[Guide] = &[
    Guide { section: "Start here", title: "Make your first edit", terms: "begin beginner start import cut export tutorial quickstart",
        intro: "Turn two pieces of footage into a single video. Your source files stay available for future edits.",
        steps: &["Open Workbench and choose Import Media… to bring in two video files. You can also drop files onto the Editor.",
        "In the Media Bin, select the first video and choose Add to Timeline. Repeat for the next video in the order you want to watch them.",
        "Select a shot in the Timeline, set Source In and Source Out in the Inspector, then choose Apply Changes. Choose Play to check the cut.",
        "Use Project → Save Project As… to keep an editable .cvproj. Choose Export MP4… to make a video you can share."] },
    Guide { section: "Start here", title: "Recover an unsaved edit", terms: "crash lost work restore autosave auto save reopen power closed recovery unexpected exit",
        intro: "ClipVault keeps one recovery copy of your timeline and media references in this profile. It updates a few seconds after you apply an edit.",
        steps: &["After an unexpected exit, open Editor → Workbench and choose Recover Edit. Check the timeline and use Project → Save Project As… to give the recovered edit a name.",
        "Choose Discard Recovery Copy to start fresh. Saving the project normally or explicitly discarding its changes clears the recovery copy. Keep the source media available so recovered edits can play."] },
    Guide { section: "Start here", title: "Import footage, stills and sound", terms: "supported formats file video mp4 png jpg jpeg wav mp3 music audio clips recording import media bin drag drop",
        intro: "The Media Bin holds the files you can use. You can use the same file several times with different trims.",
        steps: &["Choose Import Media… or drop files into the Workbench. Select one or more files in the picker.",
        "Start with an H.264 MP4 for video, a PNG or JPEG for a still, and WAV or MP3 for sound. Windows supplies the decoders for imported files.",
        "Select a video or still and add it to the Timeline. For audio, choose its role and place it at the playhead.",
        "Keep source files available after saving. To use footage from an active recording, save the desired range as a clip first and import that saved file."] },
    Guide { section: "Timeline", title: "Trim with Source In and Source Out, split or remove", terms: "cut trim in out blade razor shorten ripple delete middle edit timeline invalid trim rejected error recover recovery validation equal equals reversed",
        intro: "A trim changes each end of a shot. A split makes two independently editable pieces.",
        steps: &["Select the shot. In the Inspector set Source In to the first frame to keep and Source Out to the first frame to leave out. Open the Seconds menu and choose Frames to type using the project frame rate. For example, Out 85 keeps frame 84 when the source and project both run at 25 fps. Source In 0 means the first source picture. If that shot opens the edit, Preview calls it project frame 1. A later shot starts at its own position in the project. Frame-based trim values use the project rate. Press Enter or choose Apply Changes.",
        "If you see “The end must come after the start,” your last applied trim is still in place. In the same fields, set Source Out later than Source In and within the source duration, then apply again. At 25 fps, Source In 84 and Source Out 85 keep frame 84.",
        "To remove material in the middle, put the playhead at the first unwanted frame and choose Split.",
        "Select the piece on the right, put the playhead at the first frame you want to keep again and Split a second time.",
        "Select the unwanted middle piece and choose Remove. Later pictures shift to close the gap. A sound on a separate lane keeps its timeline start."] },
    Guide { section: "Timeline", title: "Go to an exact frame", terms: "exact frame seek search find jump timecode inspect verify frame number mixed rate cadence compare source frames",
        intro: "The Preview clock numbers pictures from 1. You can jump straight to a frame without changing the edit.",
        steps: &["Click the Preview clock or choose Go to time… on the timeline. Type #41 and press Enter for frame 41. The same field accepts seconds or minutes:seconds.",
        "Use Previous Frame and Next Frame beside Play, or press comma and period, to check the pictures on either side. In a compact timeline the View menu also offers both steps.",
        "At 25 fps, frame 41 begins at 1.600 seconds. The exclusive project end holds the last picture. When source and delivery frame rates differ, source pictures may be repeated or skipped. To verify a cut, inspect the project frame just before it and the first frame after it. Compare those same two frame numbers in the export."] },
    Guide { section: "Timeline", title: "Remove exactly one frame", terms: "nudge frame by frame step advance previous next precise frames fps numbered counter frame counter",
        intro: "Match the project frame rate to the source when the cut must land on a particular source frame.",
        steps: &["Select your video in the Media Bin to see its source frame rate. Above Preview open the fps menu and choose Match selected source or 25 fps. One frame at 25 fps lasts 0.040 seconds.",
        "Select the shot, move to the first unwanted frame and choose Split. Use the frame controls to move forward exactly once.",
        "Split the following piece at the new position. Use the timeline item picker to select the tiny middle piece, then choose Remove.",
        "Step through the join and check both neighboring frames. After exporting, check the first and last pictures and the movie duration. Removing one frame from a 100-frame, 25 fps source leaves 99 frames lasting 3.960 seconds."] },
    Guide { section: "Timeline", title: "Find the last frame and the end of the movie", terms: "frame number last frame end of file eof held picture final image freeze stop timecode clock precision decimal timestamp exclusive endpoint",
        intro: "The playback clock shows the playhead time and the project frame you see. Frame 1 starts at zero. A typed time between frames shows the picture already on screen at that time.",
        steps: &["Click the playback clock or choose Go to time. Last frame goes to the start of the final picture. End (exclusive) goes to the instant the movie finishes. For a 30 fps cut at 5.500 seconds, 5.499 still shows the preceding picture.",
        "At End, the preview holds the final picture. A 7.500-second movie at 30 fps contains 225 frames. Frame 225 starts at 7.4666667 seconds and stays on screen until 7.500 seconds.",
        "A cut between picture frames appears on the next frame. For example, at 25 fps a title starting at 11.820 s first appears at 11.840 s. If the movie ends between frame boundaries, its last picture holds only until the exact end. To place a cut on a whole frame, use frame units when trimming the preceding shot. From End, press comma to return to the start of the last frame. Press period to reach End again. For a subtitle, the End value is the instant the cue leaves the movie."] },
    Guide { section: "Timeline", title: "Reorder shots and revise a cut", terms: "place move chapter card title card shot to beginning end front first last earlier later reorder rearrange duplicate copy bookend both ends undo redo client revision version save as preview selected short truncated name",
        intro: "Each timeline occurrence has its own trims and volume, even when two shots use the same source.",
        steps: &["Use Project → Save Project As… to start a named revision of an existing edit.",
        "To keep a closing title at both ends, select it on the Video lane and choose Move or Copy → Duplicate at Beginning. The opening copy is selected for editing. Duplicate at End puts a copy at the other end, and Duplicate inserts a copy directly after the selection.",
        "Use Move or Copy → Move to Beginning or Move to End to move the selected shot in one step. Move Earlier and Move Later shift it by one position. Undo reverses a placement in one step.",
        "Click once to select a shot and keep your playhead position. Double-click the shot or choose Preview Shot on the timeline toolbar to jump to its first picture. On a very narrow timeline, open View → Preview Shot. The Video lane numbers shots in order. Use that number to distinguish copies with identical text. Hover over a shot or the item picker to read its full name.",
        "For an exact trim, enter Duration for a title, color or still, or Source Out for a video. Press Enter to apply the value, or click Apply Changes after leaving the field. Undo restores the previous length.",
        "Save the revision and reopen it to check the order before exporting."] },
    Guide { section: "Timeline", title: "Navigate a long sequence", terms: "broadcast conform conforming assembly online offline conform duration picture duration shot length penultimate zoom pan scroll horizontal scrub fit overview navigate playhead long timeline seek",
        intro: "The playhead is a position in the assembled video. A source start refers to time inside an imported file.",
        steps: &["Choose Fit (View → Fit on a compact timeline) to see the entire sequence. Open Select Item and choose the picture or sound to jump to its start. In a long list, type a shot number, name or time. Enter jumps to a single match. Title cards and stills each count as a numbered Video entry. For the penultimate shot choose the second-to-last Video entry. Zoom in to inspect the cut. To conform a video to a requested picture duration, select the occurrence and adjust Source Out in Inspector. For a 4.40-second shot beginning at Source In 2.00 s, enter 6.40 s for Source Out. To remove six frames, switch Seconds to Frames and subtract 6 from Source Out. In Seconds at 25 fps, subtract 6 ÷ 25 = 0.24 s. Press Enter to apply.",
        "Choose Pan → Pan Left or Pan Right to move the visible time window. On a compact timeline, open View → Pan. Click or drag on the ruler to seek within it.",
        "Use the frame controls to check a cut. Fit returns to the full sequence. On a narrow screen choose Timeline. Use View for Fit, Zoom, Pan and frame stepping when space is tight. Click Expand on the thumbnail for a larger picture and choose Restore to return to the fitted timeline. Drag the divider beneath the preview to change its height when available."] },
    Guide { section: "Sound", title: "Keep or mute the original camera audio", terms: "audio embedded source footage camera microphone original recorded sound mute clip split reorder duplicate",
        intro: "The audio recorded in a video follows that shot when you move, copy or trim it.",
        steps: &["Select the video shot in the timeline. In the Inspector, choose Camera audio and leave Gain at 100% to keep the original level.",
        "To quiet just this occurrence, reduce Gain or set it to 0% to mute it. Choose Apply Changes and check the preview.",
        "If the camera seems silent at 100%, temporarily move Source Out later and play across the former cut. A cue that begins exactly at Source Out is outside that trim. Choose Undo to restore the old end or keep the longer shot to include the cue. Use the separate Voice, Music and Effects lanes for additional sound. Export MP4 includes the same gains and placements."] },
    Guide { section: "Sound", title: "Mix narration and music", terms: "voiceover voice over dialog dialogue gain quiet lower music soundtrack duck ducking audio level volume tutorial music longer than video sound extends black tail match music to picture trim soundtrack",
        intro: "Give narration, music and effects their own timeline items so you can change timing and volume independently.",
        steps: &["Add the picture first and note its end time. Import voiceover and music, select each in the Media Bin, check the lane shown and choose Add. The lane picker keeps your choice for each source while you work.",
        "Select the narration and use Start on Timeline in the Inspector for a short lead-in. Use Timing → Source In to trim from the beginning of the sound itself.",
        "Select the music and open Mix. Click the Gain number, press Ctrl+A, type a percentage such as 12.5 and press Enter. You can also drag the number sideways and choose Apply Changes. Halving the percentage lowers the music by about 6 dB. Select the video to adjust its original sound separately.",
        "Sound that runs past the picture's end extends the MP4. Any extra video frames are black. To finish with the picture, go to its end time, select a sound that crosses that point and choose Timing → Set Out at Playhead. Repeat on other sounds that cross the end. Move or remove sounds that start there or later.",
        "You can also enter Source Out in Timing and choose Apply Changes. If the picture ends at 12 s, a sound that starts on the timeline at 2 s and uses Source In 1 s needs Source Out 11 s. Check the Preview clock for the new movie length.",
        "Press Space to hear the mix and check the ending. Allow playback to prepare after an edit. Click the Preview clock and choose Last frame to check the final exported picture.",
        "The Editor asks Windows for an unprocessed audio stream so you can monitor the mix directly. When the device supports only ordinary shared playback, its usual sound processing applies.",
        "During playback, Mix shows the left and right output levels. Hover over it to read both peaks in dBFS. To compare two music levels against the full mix, choose Project → Compare Music Gain…. A change from 25% to 12.5% halves the music amplitude.",
        "For ducking, split the music at the start and end of the narration and lower the middle piece. Sound splits use the exact playhead time. Picture splits use the nearest project frame."] },
    Guide { section: "Sound", title: "Compare two music gains over the same passage", terms: "a/b AB gain audition comparison compare alternate original listen playback loop start end range decibels db mute mix narration voiceover music volume loudness save both editable versions cvproj",
        intro: "Loop a short passage to hear two gains for one Music occurrence against the rest of the mix.",
        steps: &["To keep both editable versions, start with Project → Save Project As… and give the current mix a name such as Original Mix.cvproj.",
        "Put the playhead where you want to listen and choose Project → Compare Music Gain…. If there are several Music occurrences, choose one by timeline start, gain, and filename. For a selected Music item you can also use Inspector → Mix → Compare Gain… (Compare… or A/B in a narrow Inspector).",
        "Check Loop start and Loop end. The initial passage is up to five seconds. Enter timeline seconds or a time such as 00:03.250 to set either end. Keep both times inside the Music interval shown above the fields, with the end after the start and the passage at most 15 seconds long.",
        "Enter an Alternate gain. Alternate vs Original shows the change in that Music item's gain. For example, 10% to 32% reads +10.1 dB. If Original is muted, a relative difference is unavailable.",
        "Play Original and Play Alternate each start at Loop start. Playback repeats the passage until you stop or switch. Editing either loop time stops the current preview. Play again to hear the updated passage while the project playhead stays in place.",
        "Choose Keep Original or Use Alternate. Undo restores the original after a gain change. Cancel or Esc closes the comparison with the mix intact.",
        "After Use Alternate, choose Project → Save Project As… again and give the edit a different name, such as Alternate Mix.cvproj. Use Open Project… to return to either editable mix. Both projects link to the same source media."] },
    Guide { section: "Sound", title: "Place repeated sound effects", terms: "foley knocks footsteps sound design cue effects sfx beats audio snip repeat delayed delay timing offset silent silence tail ending credits half volume quiet quieter loud level gain percentage",
        intro: "Separate effects let one sound play at several points with a different level each time. Cue Markers are timeline bookmarks.",
        steps: &["Import the cue and select it in the Media Bin. Choose Go to time… on the timeline and enter the first entrance time. In a compact window use View → Go to time…. Select Effects and click Add at followed by the playhead time, or drag the source onto the Effects lane. In a narrow Media Bin, hover over or Tab to Add here to see its exact time. The arrow beside Add offers Start at 00:00.",
        "Duplicate the cue for each additional entrance. In Mix set Start on Timeline, then choose Apply Changes or press Enter.",
        "Set Gain in Mix to 50% for half amplitude on an individual occurrence. Apply Changes, then preview. Source Out in Timing trims the cue itself before the credits.",
        "Use Select Item to find Effects entries by start time and gain. Choosing an entry brings its lane into view. Adding an effect also reveals it. If the tracks need more room, scroll over them to reach an empty Effects lane. Short repeated sounds can show a start time or an adjusted gain on the track. Hover over an occurrence to check its full name, start and duration. For a nine-second still with 1.5 seconds of silence at the end, place the last effect at 7.000 s. With Source In at zero, set Timing → Source Out to 0.500 s or less. If the picture is a video with sound, also check its Camera audio gain. Preview the final seconds. Audio extending beyond the last picture adds time on a black background."] },
    Guide { section: "Timeline", title: BEAT_CUT, terms: "transition transitions crossfade cross fade soundtrack beat drop hit dissolve music overlap still title timing sound bridge waveform amplitude peak accent drum",
        intro: "A picture cut changes from one shot to the next on a single frame. Two overlapping sound occurrences can fade into one another independently of that cut.",
        steps: &["Put the still and title next to each other on the Video lane. Click the title in Select Item to find the cut time. Step back and forward to check the two pictures.",
        "For a music bed, select the audio file and the Music lane. The Add button shows the exact insertion time. Open its arrow and choose Start at 00:00 to lay the bed under the whole sequence.",
        "For a sound crossfade, overlap the end of one sound with the start of another. In Mix, set Fade out on the first and Fade in on the second to the overlap length, then Apply Changes on each. For a one-second crossfade ending at 6.00 s, start the incoming sound at 5.00 s.",
        "Look for a tall peak in the Music or Effects waveform. Zoom in around that peak, then place the picture cut or title there. Trims, gain and fades change the waveform you see.",
        "For a sharp hit, place a short effect on the Effects lane at the cut time. Play across the edit and check the exported MP4."] },
    Guide { section: "Sound", title: MUSIC_CUE, terms: "expand waveform zoom pulse beat cue marker bookmark frame accent onset drum audio seek pan",
        intro: "The expanded waveform shows a sound occurrence at a larger scale. Cue markers bookmark project time while you edit.",
        steps: &["Double-click a sound on a timeline lane or right-click it and choose Expand Waveform.",
        "Use Zoom In and Pan to examine an accent. Click the waveform to move to the nearest project frame. Use Previous Frame, Next Frame or Play to check the timing. Fit Clip shows the whole occurrence again.",
        "Choose Add Cue to mark the playhead. Remove Cue erases a cue at the current frame. Back to Timeline or Escape restores the picture workspace.",
        "Click an amber marker on the timeline ruler to jump to that cue. Cue Markers also lets you jump to, add or remove a bookmark. In a compact timeline, open View → Cue Markers. Markers save with the project and can be undone."] },
    Guide { section: "Pictures", title: "Set the duration of a still image", terms: "hold last image photo duration length timing exact seconds frames make longer shorten lengthen landscape still",
        intro: "Each occurrence of a photo or other still has its own length on the Video lane.",
        steps: &["Click the still on the Video lane, then choose Timing in the Inspector. Click the Duration value, press Ctrl+A and enter the number of seconds. Press Enter to apply.",
        "For an exact number of pictures, open the Seconds menu, choose Frames, and enter the count. The still holds for that many project frames before the next shot begins.",
        "To leave silence after a sound effect, keep the still on screen until the desired end and trim the sound earlier. Click the playback clock and choose Last frame to check the ending."] },
    Guide { section: "Pictures", title: "Make a portrait or square montage", terms: "vertical portrait horizontal landscape aspect 9:16 16:9 square canvas resolution still photo montage social fit fill crop reframe zoom in focus subject keep right-side detail scoreboard left right top bottom edges framing letterbox letterboxing black bars pillarbox border fps frame rate exact duration length seconds hold last timing image long",
        intro: "In Project Settings, set Canvas to Square · 1:1 (1080 × 1080) or Portrait · 1080 × 1920. Choose the delivery frame rate above Preview. In Framing, Fit keeps every edge and Fill crops to the canvas. Use Expand Preview for a closer look.",
        steps: &["Open Inspector. When no timeline item is selected, it shows Project Settings. With a shot selected, expand Project Settings in the Inspector. Choose a portrait or square Canvas, then Apply Project Settings. The 1080 × 1920 portrait preset is full HD. To set the output frame rate, open the fps button above Preview and choose a rate, such as 24 fps. Add pictures and videos in viewing order.",
        "Select a still and use Timing in the Inspector. Click Duration, press Ctrl+A, type the exact length in seconds (for example 2.25), then press Enter to apply. For a video, Timing shows Source In and Source Out.",
        "Choose Framing at the top of the Inspector for a video or still. Fit keeps the whole source visible, including borders, and can leave black bars. Fill crops the picture to cover the canvas. Move Horizontal Focus toward the right to keep a scoreboard or another right-side detail. Vertical Focus moves the crop up or down. Choose Apply Changes, then check the composition with Expand Preview. Each shot keeps its own framing.",
        "For an opener, choose + Title and select Beginning. Check text, framing and the final image in Preview.",
        "Export MP4… creates a file using the selected canvas and frame rate."] },
    Guide { section: "Pictures", title: "Set a custom canvas size", terms: "custom dimensions width height pixels raster resolution canvas project settings match source size 640 360 1728 1080 export",
        intro: "Use a preset or type the exact width and height of the exported picture.",
        steps: &["In the Inspector, open Canvas and choose Custom. Enter even whole numbers for Width and Height in pixels, for example 640 × 360. With a timeline item selected, look under Project Settings in the Inspector.",
        "To copy the size of a video or still, select it in the Media Bin and choose Canvas → Match Source Size. Without a selected picture, the menu uses the first video or still on the timeline.",
        "Choose Frame Rate separately. Choose Apply Project Settings, then check the framing in Preview. Custom dimensions are saved with the project, and the available Windows encoder determines which sizes can be exported."] },
    Guide { section: "Pictures", title: "Rotate or mirror a picture", terms: "sideways rotate rotation upside down flip horizontal mirror orientation photo video",
        intro: "An orientation change applies to the selected occurrence of a video or still.",
        steps: &["Select a video or still in the timeline, then choose Framing in the Inspector and find Rotation.",
        "Choose a clockwise angle. For a left-to-right reflection after rotation, select Mirror Horizontally.",
        "Choose Apply Changes. Use Expand Preview to inspect the result and Restore Preview to return to editing."] },
    Guide { section: "Sound", title: "Fade audio in or out", terms: "smooth volume soften ending end ramp fade fades audio music click optional gain",
        intro: "A fade gradually changes volume while preserving your original recording.",
        steps: &["Select a sound occurrence or a video shot with audio. In the Inspector, choose Mix for a sound or Camera audio for a video. Set Fade in or Fade out in seconds.",
        "Choose Apply Changes and play across the boundary. Set a fade back to zero to remove it.",
        "Splitting a sound during a fade preserves the level on both sides of the cut."] },
    Guide { section: "Pictures", title: CAPTION_GUIDE, terms: "readable readability legibility legible bilingual multilingual subtitle subtitles caption captions accessibility srt subrip transcript closed open burned burn cue boundaries text position bottom top background frame counter scoreboard legible keep visible size font larger bigger edge margin inset safe area lower third bottom third adjacent consecutive next subtitle after cue unicode utf-8 utf-16 encoding accents accented characters bom ansi",
        intro: "Time a subtitle to speech, burn it into the shared MP4, or save a separate SubRip file.",
        steps: &["Open Captions… and choose New at Playhead. Enter Caption text. Press Enter within the text box for a second language on a new line. Click a time, use Ctrl+A and type seconds or minutes:seconds, then press Enter. Choose Add Caption.",
        "For consecutive subtitles, select a saved caption in the list and choose New after cue. The next Start uses the saved exclusive End. The draft uses up to two seconds of free space before the next subtitle or the project end. Enter the wording and choose Add Caption.",
        "Look below the time ruler for Captions when the project contains only subtitles. When it also contains title overlays, the lanes are labeled Text. The editor uses the same lane for items that do not overlap and opens a second lane when they do. Scroll the lanes if you have more than two overlapping rows. Click a cue to see the first picture at or after its start. Click its right edge for the first picture at or after its exclusive end. At 25 fps a cue ending at 5.500 s disappears at frame time 5.520 s. A cue ending with the movie holds on the last picture when you seek to the end. Double-click a cue to edit it, then choose Save Caption.",
        "The readout next to or below Preview shows the current subtitle. In a compact preview it wraps to two lines when there is room. Hover over a longer cue or focus it and press Enter to read the full text. Use Expand Preview when the smallest layout has no room for the readout. Then choose Focus Preview to judge caption placement on a larger picture. In Captions…, scroll the cue list to reach additional rows.",
        "Choose Top or Bottom under Position and Standard or Large under Size. Inset moves all subtitles from the selected edge by 0–25% of the canvas height and is saved in the .cvproj. To keep the entire bottom third clear, choose Top with 25% inset and check the tallest cue in Expand Preview. With Bottom and 25% inset, the caption’s lower edge is three quarters of the way down the picture, inside the bottom third. Check title overlays separately because they have their own position, type size and backing.",
        "For an eight-second bilingual edit, try consecutive subtitles at 0–4 and 4–8 seconds with Top and 25% inset. Independently place a small opening title at the top from 0–2 seconds and an announcement at the center from 5–8 seconds. Check the captions and both titles across their starting and ending frames, including any backing that could cross into the bottom third.",
        "Import SRT… accepts UTF-8 with or without a byte order mark (BOM), and UTF-16 with a BOM. If an older ANSI file fails to import or accents look wrong, save a copy as UTF-8 in your text editor, check its wording, and import that copy.",
        "Export SRT… writes cue text and times as UTF-8 without a BOM. Choose a fresh filename. Size and position are applied in the preview and burned into Export MP4…. The player sets the appearance of a separately loaded SRT. For closing credits that appear only in the movie, add a separate title card with + Title and choose End.",
        "Start is the first included time and End is the first time without that cue. Check both sides with Previous Frame and Next Frame."] },
    Guide { section: "Pictures", title: "Show closing credits on black after video", terms: "black after video last picture footage closing end credits captions subtitles blank screen extend hold tail",
        intro: "For closing credits in the movie only, choose + Title, enter the text and select End. To include the credits in the subtitle file too, add a caption after the video.",
        steps: &["Seek to the end of the last picture. Open Captions… and choose New at Playhead. Enter the credit, set Start and End, then choose Add Caption.",
        "The cue appears below the time ruler in a Captions lane, or a Text lane when the project also has title overlays. Click its start or right edge and step with comma or period to check the cut to black. The end time is the first instant without the cue. At the end of the project the monitor holds the last exported frame. At 30 fps a 7.500-second movie has 225 frames, and the last one starts at 7.4666667 seconds.",
        "Choose Export MP4… for the finished movie. Captions → Export SRT… includes subtitle cues and leaves out title cards and title overlays."] },
    Guide { section: "Timeline", title: "Keyboard shortcuts and a larger preview", terms: "keys keyboard hotkeys shortcuts shortcut play pause step nudge enlarge expand restore save undo bigger monitor focus preview preparing playback",
        intro: "Use these shortcuts when editing in the Workbench.",
        steps: &["Choose Go to time… on the timeline, View → Go to time… in a small window, or click the playback clock. Type seconds or minutes:seconds and press Enter. Last frame jumps to the start of the final picture. End (exclusive) jumps to the instant after the movie while holding that same picture. Project frame numbers in the playback clock start at 1. Space plays or pauses. Comma steps back one frame and period steps forward. S splits the selected item and Delete removes it.",
        "When Play shows Preparing…, ClipVault is preparing the picture and sound. Click Preparing… or press Space to cancel. Ctrl+Z undoes and Ctrl+Y redoes. Ctrl+I imports media. Ctrl+O opens a project, Ctrl+S saves, and Ctrl+Shift+S saves a new version.",
        "Choose Expand Preview above the picture for a larger monitor. The small thumbnail also expands when clicked. On a short window the expanded monitor keeps frame controls and the scrub bar together. In the expanded monitor, choose Focus Preview to give the picture the work area at any canvas shape. Play, the frame buttons, the scrub bar, the frame clock and any subtitle readout stay available. Exit Focus or Esc returns to the expanded layout you were using. Esc first dismisses an open menu or dialog, or leaves the active text field. Restore Preview returns to the editing overview."] },
    Guide { section: "Pictures", title: TITLE_OVERLAY, terms: "title overlay text over photo lower third superimpose typography large small center position headline opening text wrap wrapping live preview headline wraps transparent remove black box background backing stacked staggered overlapping two text titles simultaneous invitation",
        intro: "An overlay adds text for a chosen time while the picture and its sound continue underneath.",
        steps: &["Seek to the first frame that needs the text. Choose + Title, or Edit → + Title in a compact timeline, and select Over footage. Type the title and its duration, then choose the position and type size. Choose No backing to place the letters directly on the picture, or Black backing for contrast. Title preview shows the actual picture and line wrapping as you type. Add a line break or choose a smaller size to change the wrap.",
        "Choose Add to Timeline. Double-click the title in the Text lane to change its wording, start, exclusive end, size or position. Scale adjusts this title to 50–175% of its fitted type size. With Black backing selected, Extra padding adds space around the text, up to 6% of canvas height. Watch the title preview, then choose Save Title.",
        "For staggered titles, place a top headline over the footage from 4 to 11 seconds. At 6 seconds add a second title at the bottom for 5 seconds. Both appear from 6 to 11 seconds. Double-click either Text lane to adjust that title independently.",
        "Export MP4 includes the title in the picture. Export SRT includes only subtitle cues. To give a title its own full-screen shot, choose Title card instead."] },
    Guide { section: "Pictures", title: "Add a title card or solid color", terms: "slate title text credit opening chapter intertitle black blank color matte",
        intro: "Title cards and color frames occupy time in the picture sequence.",
        steps: &["Choose + Title, or Edit → + Title in a compact timeline. Enter the text and duration, then choose Beginning for an opener or End for credits. Add to Timeline inserts the card in one step.",
        "Use + Color to add a plain frame. A short color frame can separate sections or give the soundtrack an intentional tail.",
        "Select the card to adjust its properties, then move it into position. Check it in the preview at the final canvas shape."] },
    Guide { section: "Files", title: "Save, reopen and move a project", terms: "save as open cvproj portable external file preserve share move handoff editable revision",
        intro: "A .cvproj stores edit decisions and links to your source files. An MP4 export contains the finished picture and sound.",
        steps: &["Use Project → Save Project As… for the first save or a new version. Save Project updates the current edit. For a revised MP4, choose Export MP4…. The file picker suggests the next available version, such as Game (2).mp4. If you choose an existing file, use Choose new filename… to retry.",
        "Copy the project and its media together. Keep each relative subfolder in the same place, including any sibling folders holding footage. Open the transferred project and check the Media Bin for Missing.",
        "To gather the edit and Media Bin in one new folder, choose Project → Collect Portable Project…. Open the collected .cvproj after moving the whole folder and play across a cut.",
        "Open Project… loads the sequence and all its edits. An offline source can be restored with Relink Media….",
        "To share the finished video for viewing, use Export MP4… and share that output."] },
    Guide { section: "Files", title: "Collect a portable project", terms: "collect package archive move transfer send handoff editable portable media footage sources deliver",
        intro: "Collect the current edit, including unsaved timeline changes, and a copy of every imported file in a new folder. The open project and original media stay untouched.",
        steps: &["Choose Project → Collect Portable Project…. In the picker, browse to the location for the handoff and enter a new folder name. For example, Screening can contain Festival.cvproj and a Media subfolder.",
        "If a source is missing, use Relink Media in the Media Bin and try again. If the name is occupied, click Choose New Folder… in the status row and enter a fresh folder name.",
        "When collection finishes, choose Open Handoff Folder. Move that whole folder, then open the .cvproj inside it. If the original project has unsaved edits, choose Discard Changes to leave the original as it was, or Save and Continue to update it too. Both choices keep the edits you collected. Check playback in the moved project. Use Export MP4… for a finished video."] },
    Guide { section: "Files", title: "Find missing media and relink it", terms: "wrong file undo mistaken replacement picture thumbnail compare takes same name missing offline dashed underline dotted not found broken moved renamed locate reconnect relink original sources file",
        intro: "A dashed underline on a timeline clip marks missing media. Wider clips also say Offline. Relinking restores every occurrence of the source and keeps its trims, placement and gain.",
        steps: &["Choose Relink beside the project name to locate the first missing source. In the file picker, select the original media at its new location.",
        "To choose a particular source, select its missing row in the Media Bin and choose Relink Media…. Hover over the row for its complete path, or right-click to read and copy the filename.",
        "Use the same kind of media with enough duration to cover your trims. If the filename, length, dimensions or frame rate differ, compare the original and replacement. The prompt shows a small picture from the proposed video or still when available. Audio shows its duration. Use the file details if the picture is still loading or unavailable. Choose Use Replacement to accept a renamed file or another intended version. If another Media Bin item already uses the file, compare the two filenames. Choose Another File… picks a different replacement. Use for Both deliberately links both items to that file. Cancel keeps the current project. Preview every occurrence. If you picked the wrong file, choose Undo or press Ctrl+Z before making another edit. Select the missing item again, choose its correct replacement, then save."] },
    Guide { section: "Files", title: "Export a second version", terms: "export a second version v2 alternate revised revision preserve first filename save copy deliver another output",
        intro: "Give a revised movie its own filename so both deliveries stay available.",
        steps: &["Save the editable revision with Project → Save Project As… if you want to keep both projects.",
        "Choose Export MP4…. When the previous movie still exists, the suggested filename adds a number, such as Tutorial (2).mp4. You can also type your own version name.",
        "If you select an occupied filename, choose Choose new filename… and pick a fresh name. Open Output Folder shows the delivery beside the original."] },
    Guide { section: "Files", title: "Export, cancel and find the result", terms: "render publish publishing publishable deliver delivery movie broadcast master final encode job mp4 progress cancel overwrite existing location destination folder output share sharing",
        intro: "Preview and export use the same shot order, source trims, timing and audio levels.",
        steps: &["Check the canvas, frame rate and end of the timeline. Choose Export MP4… and select a new output filename.",
        "If you choose Cancel Export, wait for Export cancelled and check the filename in the activity row. Choose Retry same name to render to the same folder and filename, or Choose new filename… to open the picker with a different name suggested. In a narrow window, open Export cancelled to find both choices.",
        "After completion, choose Open Output Folder to find the MP4. An occupied export name is refused and the existing file is preserved. Choose a fresh filename and retry. If the Editor names missing footage, choose Relink Media… and locate the source. Details opens long error messages."] },
    Guide { section: "Timeline", title: "Check a cut between camera angles", terms: "check verify cut camera change switch angle match continuity playback boundary join",
        intro: "At a hard cut the outgoing shot ends immediately before the first frame of the incoming shot.",
        steps: &["Open Select Item and choose the incoming video occurrence. The clock moves to that shot’s first frame.",
        "Pause and step back once with Previous Frame or comma. Step forward with Next Frame or period to compare both pictures. Play across the cut to check the audio.",
        "For an exported master, open the MP4 and check the same time and the two neighboring frames."] },
    Guide { section: "Files", title: "Source color in an exported MP4", terms: "source color colour export broadcast BT.709 BT.601 SDR full limited range matrix signal metadata colour space",
        intro: "A recording’s color declaration tells a player how to display its encoded pixels.",
        steps: &["A clip cut that copies the picture stream keeps its source color declaration. ClipVault recordings carry a limited-range BT.709 declaration.",
        "For an Editor sequence made of supported, tagged SDR camera shots with original framing, ClipVault labels the limited-range SDR output with BT.709 primaries and transfer. Windows uses a BT.601 color matrix for canvases up to 576 pixels tall and BT.709 above that.",
        "Other compositions use the Windows renderer’s default color handling. For a color-critical delivery, inspect the finished MP4 in the intended player, especially for untagged or HDR footage."] },
    Guide { section: "Start here", title: "Cut a highlight and its replay", terms: "sports gameplay highlight replay two cameras angles archive recording boundary match cut exclusive source out frame units",
        intro: "Cut the wide shot on the action, then show the same play from a second angle. The Preview clock counts the edited sequence from frame 1. Source In and Source Out count offsets from the start of the imported file.",
        steps: &["For two existing video files, choose Editor → Workbench → Import Media… and select both angles. If the play is still in 24/7 Recordings, mark it there, save the selected range as a clip, then import that clip with the second angle.",
        "In the Media Bin, select the wide shot and choose Add to Timeline. Repeat with the replay. For an exact delivery size, open Project Settings in the Inspector, choose Canvas → Custom, enter the width and height, then apply the settings. Select each shot and use Inspector → Framing → Fit to keep its whole picture. Leave Camera audio at 100% to keep the original sound.",
        "For a 25 fps source with a burned-in counter starting at 000, choose Frames in the Inspector’s Seconds menu. In 50 and Out 100 keep source pictures 050 through 099. If that shot opens the sequence, those pictures are timeline frames 1 through 50. Step past the cut to check the replay’s first picture.",
        "Match the footage using the fps menu above Preview. Use Previous Frame and Next Frame, or comma and period, to check both sides of the cut. Under Project, choose Save Project As… to keep the editable cut. Reopen the .cvproj to check both angles, then export the finished MP4 from the Workbench."] },
];

fn search_terms(query: &str) -> impl Iterator<Item = &str> {
    let has_words = query.chars().any(char::is_alphabetic);
    query.split(|c: char| !c.is_alphanumeric()).filter(move |word| {
        // Example times and frame numbers should not outweigh the action in a question.
        let number = word.strip_suffix("sec").or_else(|| word.strip_suffix("fps")).or_else(|| word.strip_suffix('s')).unwrap_or(word);
        (!has_words || !number.chars().all(char::is_numeric)) && !matches!(*word,
            "" | "a" | "an" | "the" | "how" | "do" | "does" | "i" | "my" | "it" | "to" | "can" | "t" |
            "what" | "where" | "is" | "with" | "for" | "of" | "and" | "at")
    })
}

fn has_term(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|token| {
        if token.starts_with(word) { return true; }
        // Searchers often describe a finished or ongoing action: published, moving, trimming.
        for suffix in ["ing", "ed", "es", "s"] {
            let Some(root) = word.strip_suffix(suffix).filter(|root| root.len() >= 3) else { continue };
            if token == root || token.strip_suffix('e') == Some(root) { return true; }
            if matches!(suffix, "ing" | "ed") && root.strip_prefix(token).is_some_and(|extra| {
                extra.len() == 1 && token.ends_with(extra) && extra.as_bytes()[0].is_ascii_alphabetic()
            }) { return true; }
        }
        word.strip_suffix("ies").zip(token.strip_suffix('y'))
            .is_some_and(|(root, stem)| root.len() >= 2 && root == stem)
    })
}

fn rank(guide: &Guide, query: &str) -> Option<usize> {
    if query.is_empty() { return Some(0); }
    let title = guide.title.to_lowercase();
    let body = format!("{} {} {} {}", guide.section, guide.intro, guide.terms, guide.steps.join(" ")).to_lowercase();
    let mut score = 0;
    let mut terms = 0;
    let mut matched = 0;
    let query = query.to_lowercase();
    for word in search_terms(&query) {
        terms += 1;
        let weight = if has_term(&title, word) { 5 } else if has_term(guide.terms, word) { 3 }
            else if has_term(&body, word) { 1 } else { 0 };
        if weight > 0 { matched += 1; score += weight; }
    }
    if terms == 0 { return Some(0); }
    // A descriptive extra word should not hide a guide that matches the rest of a question.
    (matched * 3 >= terms * 2).then_some(score + if terms == matched { 20 } else { 0 })
}

pub(crate) fn show(ui: &mut Ui, state: &mut Wiki) {
    ui.label(theme::heading("Editor Wiki"));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 55.0).max(30.0);
        let search = ui.add(egui::TextEdit::singleline(&mut state.query).hint_text("Search guides, tools or a task").desired_width(width));
        if ui.add_enabled(!state.query.is_empty(), egui::Button::new("Clear")).clicked() {
            state.query.clear();
            search.request_focus();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.section, None, "All topics");
        for name in ["Start here", "Timeline", "Sound", "Pictures", "Files"] {
            ui.selectable_value(&mut state.section, Some(name), name);
        }
    });
    let new_search = state.last_search.as_ref().is_none_or(|(query, section)| query != &state.query || *section != state.section);
    if new_search {
        state.linked_topic = None;
        let query = state.query.trim().to_lowercase();
        state.results = GUIDES.iter().enumerate()
            .filter(|(_, g)| state.section.is_none_or(|section| section == g.section))
            .filter_map(|(i, g)| rank(g, &query).map(|score| (i, score))).collect();
        let words = search_terms(&query).collect::<Vec<_>>();
        let title_hit = |i: usize| {
            let title = GUIDES[i].title.to_lowercase();
            words.len() >= 2 && words.iter().all(|word| has_term(&title, word))
        };
        state.results.sort_by_key(|&(i, score)| (!title_hit(i), std::cmp::Reverse(score), i));
        state.matching_titles = state.results.iter().take_while(|&&(i, _)| title_hit(i)).count();
        state.show_related = false;
        if let Some(&(first, _)) = state.results.first() { state.topic = first; }
        state.last_search = Some((state.query.clone(), state.section));
    }
    if state.results.is_empty() {
        ui.add_space(12.0);
        ui.label("No matching guides.");
        if ui.button("Show all topics").clicked() { state.query.clear(); state.section = None; }
        return;
    }
    let mut visible = state.results.as_slice();
    if state.matching_titles > 0 && state.matching_titles < visible.len() {
        ui.checkbox(&mut state.show_related, "Show related guides");
        if !state.show_related {
            visible = &visible[..state.matching_titles];
            if !visible.iter().any(|&(id, _)| id == state.topic) { state.topic = visible[0].0; }
        }
    }
    ui.separator();
    let displayed = state.linked_topic.unwrap_or(state.topic);
    let reset_scroll = new_search || state.last_article != Some(displayed);
    state.last_article = Some(displayed);
    if ui.available_width() >= 650.0 {
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
        let split = rect.left() + (rect.width() * 0.32).clamp(200.0, 285.0);
        let list_rect = egui::Rect::from_min_max(rect.min, egui::pos2(split - 7.0, rect.bottom()));
        let article_rect = egui::Rect::from_min_max(egui::pos2(split + 7.0, rect.top()), rect.max);
        let mut list = ui.new_child(egui::UiBuilder::new().id_salt("wiki-sections").max_rect(list_rect));
        egui::ScrollArea::vertical().id_salt("wiki-list").show(&mut list, |ui| links(ui, &mut state.topic, &mut state.linked_topic, visible, false));
        let mut reader = ui.new_child(egui::UiBuilder::new().id_salt("wiki-guide").max_rect(article_rect));
        let mut scroll = egui::ScrollArea::vertical().id_salt(("wiki-article", displayed));
        if reset_scroll { scroll = scroll.vertical_scroll_offset(0.0); }
        scroll.show(&mut reader, |ui| article(ui, state.topic, &mut state.linked_topic));
    } else {
        let mut scroll = egui::ScrollArea::vertical().id_salt(("wiki-narrow", displayed));
        if reset_scroll { scroll = scroll.vertical_scroll_offset(0.0); }
        scroll.show(ui, |ui| {
            egui::ComboBox::from_id_salt("wiki-choose").width(ui.available_width().max(1.0)).truncate()
                .selected_text(GUIDES[displayed].title).show_ui(ui, |ui| links(ui, &mut state.topic, &mut state.linked_topic, visible, true));
            ui.add_space(8.0);
            article(ui, state.topic, &mut state.linked_topic);
        });
    }
}

fn links(ui: &mut Ui, topic: &mut usize, linked: &mut Option<usize>, results: &[(usize, usize)], popup: bool) {
    for &(i, _) in results {
        if ui.add(egui::Button::selectable(*topic == i, GUIDES[i].title).wrap()).clicked() {
            *topic = i;
            *linked = None;
            if popup { ui.close_kind(egui::UiKind::Popup); }
        }
    }
}

fn article(ui: &mut Ui, topic: usize, linked: &mut Option<usize>) {
    let guide = &GUIDES[linked.unwrap_or(topic)];
    if linked.is_some() && ui.small_button("Back to selected guide").clicked() { *linked = None; }
    ui.label(theme::small(guide.section));
    ui.add(egui::Label::new(RichText::new(guide.title).size(22.0).strong()).wrap());
    ui.add_space(5.0);
    ui.add(egui::Label::new(guide.intro).wrap());
    ui.add_space(7.0);
    for (i, step) in guide.steps.iter().enumerate() {
        ui.horizontal_top(|ui| {
            ui.label(theme::small(format!("{}.", i + 1)));
            ui.add(egui::Label::new(*step).wrap());
        });
        ui.add_space(6.0);
    }
    for &title in related_guides(guide.title) {
        if ui.link(title).clicked() {
            *linked = GUIDES.iter().position(|entry| entry.title == title).filter(|&target| target != topic);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn beat_and_title_references_open_even_outside_the_active_search() {
        let ctx = egui::Context::default();
        let mut state = Wiki { query: BEAT_CUT.to_owned(), section: Some("Timeline"), ..Default::default() };
        let draw = |state: &mut Wiki| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, state));
            output.textures_delta.clear();
        };
        draw(&mut state);
        assert_eq!(GUIDES[state.topic].title, BEAT_CUT);
        for title in related_guides(BEAT_CUT) {
            let id = GUIDES.iter().position(|entry| entry.title == *title).unwrap();
            assert!(related_guides(title).contains(&BEAT_CUT));
            state.linked_topic = Some(id);
            draw(&mut state);
            assert_eq!(state.last_article, Some(id));
            assert_eq!(state.section, Some("Timeline"));
            assert_eq!(state.query, BEAT_CUT);
        }
        state.query = "frames".into();
        draw(&mut state);
        assert!(state.linked_topic.is_none());
    }

    #[test]
    fn understands_common_forms_of_editor_actions() {
        for (entry, search) in [
            ("publish", "published"), ("move", "moving"), ("trim", "trimming"),
            ("frame", "frames"), ("copy", "copies"), ("clip", "clipped"),
        ] {
            assert!(has_term(entry, search), "{entry} should match {search}");
        }
        assert!(!has_term("camera", "camping"));
        assert!(!has_term("a", "added"));
    }

    #[test]
    fn opens_the_relevant_article_for_common_editing_requests() {
        let ctx = egui::Context::default();
        let mut state = Wiki::default();
        for (query, title) in [
            ("move chapter card", "Reorder shots and revise a cut"),
            ("duplicate at beginning", "Reorder shots and revise a cut"),
            ("copy title to both ends", "Reorder shots and revise a cut"),
            ("preview selected shot", "Reorder shots and revise a cut"),
            ("publish", "Export, cancel and find the result"),
            ("published movie", "Export, cancel and find the result"),
            ("broadcast master", "Export, cancel and find the result"),
            ("conform", "Navigate a long sequence"),
            ("picture duration", "Navigate a long sequence"),
            ("exact frame", "Go to an exact frame"),
            ("Source Out", "Trim with Source In and Source Out, split or remove"),
            ("Source In", "Trim with Source In and Source Out, split or remove"),
            ("invalid trim", "Trim with Source In and Source Out, split or remove"),
            ("recover invalid trim", "Trim with Source In and Source Out, split or remove"),
            ("source out equals source in", "Trim with Source In and Source Out, split or remove"),
            ("the end must come after the start", "Trim with Source In and Source Out, split or remove"),
            ("source color", "Source color in an exported MP4"),
            ("music waveform", "Find a music accent and mark a cue"),
            ("remove black title box", "Overlay a title on footage or a still"),
            ("expand waveform and mark a cue", "Find a music accent and mark a cue"),
            ("preview title wrapping", "Overlay a title on footage or a still"),
            ("title over a photo", "Overlay a title on footage or a still"),
            ("How can I hear my mix and check the end of the movie?", "Mix narration and music"),
            ("music longer than video", "Mix narration and music"),
            ("match music to picture", "Mix narration and music"),
            ("How do I fade the music out at the end?", "Fade audio in or out"),
            ("collect portable project", "Collect a portable project"),
            ("check a cut", "Check a cut between camera angles"),
            ("check camera change", "Check a cut between camera angles"),
            ("highlight replay", "Cut a highlight and its replay"),
            ("right-side detail", "Make a portrait or square montage"),
            ("exact still duration 2.25 seconds", "Set the duration of a still image"),
            ("how do I set a still to 7.83 seconds", "Set the duration of a still image"),
            ("how can I make the last still hold for 3.25 seconds?", "Set the duration of a still image"),
            ("make the last image 4.2s long", "Set the duration of a still image"),
            ("still duration", "Set the duration of a still image"),
            ("portrait 24fps", "Make a portrait or square montage"),
            ("verify mixed rate frame number", "Go to an exact frame"),
            ("custom canvas width 640 360", "Set a custom canvas size"),
            ("focus preview", "Keyboard shortcuts and a larger preview"),
            ("preparing playback", "Keyboard shortcuts and a larger preview"),
            ("vertical video keep scoreboard visible", "Make a portrait or square montage"),
            ("readable captions", CAPTION_GUIDE),
            ("lower third", CAPTION_GUIDE),
            ("keep the bottom third clear", CAPTION_GUIDE),
            ("lower third title", TITLE_OVERLAY),
            ("adjacent captions", CAPTION_GUIDE),
            ("start the next subtitle after a cue", CAPTION_GUIDE),
            ("staggered titles", TITLE_OVERLAY),
            ("wrong file relink", "Find missing media and relink it"),
            ("caption size", "Add timed captions or import subtitles"),
            ("larger subtitles", "Add timed captions or import subtitles"),
            ("UTF-8", "Add timed captions or import subtitles"),
            ("SRT export encoding", "Add timed captions or import subtitles"),
            ("go to exact frame #48", "Go to an exact frame"),
            ("end of file", "Find the last frame and the end of the movie"),
        ] {
            state.query = query.to_owned();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, &mut state));
            output.textures_delta.clear();
            assert_eq!(GUIDES[state.topic].title, title, "search for {query}");
        }
    }

    #[test]
    fn portrait_guide_contains_the_preview_frame_rate_shortcut() {
        let ctx = egui::Context::default();
        let mut state = Wiki { query: "portrait 24 fps".to_owned(), ..Wiki::default() };
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| show(ui, &mut state));
        output.textures_delta.clear();
        let guide = &GUIDES[state.topic];
        assert_eq!(guide.title, "Make a portrait or square montage");
        assert!(guide.intro.contains("Square · 1:1 (1080 × 1080)"));
        assert!(guide.intro.contains("Portrait · 1080 × 1920"));
        assert!(guide.steps.iter().any(|step| step.contains("fps button above Preview")));
    }

    #[test]
    fn search_finds_workflows_by_user_vocabulary() {
        for (query, expected) in [("black after video", "closing credits"), ("caption boundaries", "captions"), ("missing file", "relink"), ("frame counter", "one frame"), ("how do I nudge a frame", "one frame"),
            ("voiceover music", "narration"), ("camera audio", "camera audio"), ("portrait montage", "portrait"), ("penultimate shot", "long sequence"), ("publish", "Export, cancel"), ("publish movie", "Export, cancel"), ("cancel export", "Export"), ("export a second version", "second version"),
            ("move shot to beginning", "Reorder"), ("move title to front", "Reorder"), ("move chapter card", "Reorder"), ("move closing chaptercard to front", "Reorder"), ("save as revision", "revise"), ("transition", "crossfade"), ("crossfade", "crossfade"), ("foley", "effects"), ("effects cue", "effects"), ("silent tail", "effects"), ("half volume", "effects"), ("last frame", "last frame"), ("end of file", "last frame"), ("timecode", "last frame"), ("right-side detail", "portrait"), ("letterbox", "portrait"), ("crop fill focus", "portrait")] {
            assert!(GUIDES.iter().any(|g| g.title.to_lowercase().contains(&expected.to_lowercase()) && rank(g, query).is_some()), "{query}");
        }
        assert!(GUIDES.iter().all(|g| rank(g, "unfindable0001").is_none()));
    }
}
