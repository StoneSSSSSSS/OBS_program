//! Subtitle cues use the same project clock as pictures and audio.
use super::{Id, Project, Span};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::ops::RangeInclusive;
use std::path::Path;

pub const CAPTION_INSET_PERCENT: RangeInclusive<u8> = 0..=25;
pub const DEFAULT_CAPTION_INSET_PERCENT: u8 = 6;
pub const TITLE_SCALE_PERCENT: RangeInclusive<u8> = 50..=175;
pub const TITLE_PADDING_PERCENT: RangeInclusive<u8> = 0..=6;

pub(super) fn default_caption_inset() -> u8 {
    DEFAULT_CAPTION_INSET_PERCENT
}

pub(super) fn is_default_caption_inset(value: &u8) -> bool {
    *value == DEFAULT_CAPTION_INSET_PERCENT
}

fn default_title_scale() -> u8 {
    100
}

fn is_default_title_scale(value: &u8) -> bool {
    *value == default_title_scale()
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptionPosition { #[default] Bottom, Top }

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptionSize {
    #[default]
    Standard,
    Large,
}

impl CaptionSize {
    pub(super) fn is_standard(&self) -> bool {
        *self == Self::Standard
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitlePosition { Top, #[default] Center, Bottom }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitleSize { Small, #[default] Medium, Large }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitleBacking {
    #[default]
    Black,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayStyle {
    pub position: TitlePosition,
    pub size: TitleSize,
    #[serde(default)]
    pub backing: TitleBacking,
    #[serde(default = "default_title_scale", skip_serializing_if = "is_default_title_scale")]
    pub scale_percent: u8,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extra_padding_percent: u8,
}

impl Default for OverlayStyle {
    fn default() -> Self {
        Self {
            position: TitlePosition::default(),
            size: TitleSize::default(),
            backing: TitleBacking::default(),
            scale_percent: default_title_scale(),
            extra_padding_percent: 0,
        }
    }
}

impl OverlayStyle {
    pub(super) fn validate(self) -> Result<()> {
        ensure!(TITLE_SCALE_PERCENT.contains(&self.scale_percent), "Choose a title scale from 50% to 175%.");
        ensure!(TITLE_PADDING_PERCENT.contains(&self.extra_padding_percent), "Choose extra title padding from 0% to 6%.");
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caption {
    pub id: Id,
    pub range: Span,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<OverlayStyle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionRun {
    pub range: Span,
    pub text: String,
}

fn timecode(s: &str) -> Result<u64> {
    let (hours, rest) = s.split_once(':').context("Use hours:minutes:seconds,milliseconds.")?;
    let (minutes, rest) = rest.split_once(':').context("Missing seconds in subtitle time.")?;
    let (seconds, fraction) = rest.split_once([',', '.']).context("Missing milliseconds in subtitle time.")?;
    ensure!((1..=3).contains(&fraction.len()) && fraction.bytes().all(|c| c.is_ascii_digit()), "Invalid subtitle milliseconds.");
    let (h, m, s): (u64, u64, u64) = (hours.parse()?, minutes.parse()?, seconds.parse()?);
    ensure!(m < 60 && s < 60, "Subtitle minutes and seconds must be below 60.");
    let ms: u64 = fraction.parse()?;
    let total = u128::from(h) * 3_600_000 + u128::from(m) * 60_000 + u128::from(s) * 1000
        + u128::from(ms * 10u64.pow(3 - fraction.len() as u32));
    ensure!(total * 10_000 <= i64::MAX as u128, "Subtitle time is too large.");
    Ok((total * 10_000) as u64)
}

fn stamp(ms: u64) -> String {
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1000)
}

fn decode(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        ensure!(bytes.len() % 2 == 0, "Incomplete UTF-16 subtitle file.");
        let little = bytes[0] == 0xff;
        let units: Vec<_> = bytes[2..].chunks_exact(2).map(|p| {
            if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) }
        }).collect();
        return String::from_utf16(&units).context("Invalid UTF-16 subtitles.");
    }
    Ok(std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
        .context("Save subtitles in UTF-8 or UTF-16.")?.to_owned())
}

fn parse_srt(text: &str) -> Result<Vec<CaptionRun>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized.lines().peekable();
    let mut cues = Vec::new();
    while let Some(line) = lines.next() {
        if line.trim().is_empty() { continue; }
        let timing = if line.trim().bytes().all(|c| c.is_ascii_digit()) {
            lines.next().context("Subtitle number has no time range.")?
        } else { line };
        let (a, b) = timing.split_once("-->").with_context(|| format!("Missing time range in subtitle {}.", cues.len() + 1))?;
        let start = timecode(a.trim())?;
        let end = timecode(b.split_whitespace().next().unwrap_or(""))?;
        ensure!(end > start, "Subtitle {} ends before it starts.", cues.len() + 1);
        let mut words = Vec::new();
        while let Some(next) = lines.peek() {
            if next.trim().is_empty() { break; }
            words.push(lines.next().unwrap().trim());
        }
        ensure!(!words.is_empty(), "Subtitle {} has no text.", cues.len() + 1);
        cues.push(CaptionRun { range: Span { start, end }, text: words.join("\n") });
    }
    ensure!(!cues.is_empty(), "No subtitles found.");
    Ok(cues)
}

impl Project {
    /// Combined text at this instant and the interval over which it stays the same.
    pub fn caption_run_at(&self, at: u64) -> CaptionRun {
        let mut range = Span { start: 0, end: u64::MAX };
        let mut text = String::new();
        for cue in self.captions.iter().filter(|cue| cue.overlay.is_none()) {
            if at < cue.range.start {
                range.end = range.end.min(cue.range.start);
            } else if at >= cue.range.end {
                range.start = range.start.max(cue.range.end);
            } else {
                range.start = range.start.max(cue.range.start);
                range.end = range.end.min(cue.range.end);
                if !text.is_empty() { text.push('\n'); }
                text.push_str(&cue.text);
            }
        }
        CaptionRun { range, text }
    }

    pub fn caption(&mut self, text: String, range: Span) -> Result<Id> {
        self.timed_text(text, range, None)
    }

    pub fn timed_text(&mut self, text: String, range: Span, overlay: Option<OverlayStyle>) -> Result<Id> {
        ensure!(!text.trim().is_empty(), "Enter the caption text.");
        range.check(i64::MAX as u64)?;
        if let Some(style) = overlay {
            style.validate()?;
        }
        let id = self.allocate_id()?;
        self.captions.push(Caption { id, range, text, overlay });
        Ok(id)
    }

    pub fn import_srt(&mut self, path: &Path) -> Result<usize> {
        const LIMIT: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "Subtitle file exceeds 8 MB.");
        let cues = parse_srt(&decode(&bytes)?)?;
        let count = cues.len();
        ensure!(self.next_id.checked_add(count as u64).is_some(), "Too many subtitle cues.");
        for cue in cues { self.caption(cue.text, cue.range)?; }
        Ok(count)
    }

    pub fn export_srt(&self, path: &Path) -> Result<()> {
        ensure!(path.extension().and_then(|x| x.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("srt")), "Use the .srt extension.");
        let mut cues: Vec<_> = self.captions.iter().filter(|cue| cue.overlay.is_none()).collect();
        if cues.is_empty() { bail!("Add a subtitle before exporting an SRT."); }
        let path = std::path::absolute(path)?;
        let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Choose an output folder.")?)?;
        cues.sort_by_key(|cue| (cue.range.start, cue.id));
        for (i, cue) in cues.into_iter().enumerate() {
            let a = cue.range.start / 10_000;
            let b = (cue.range.end / 10_000).max(a + 1);
            writeln!(file, "{}\n{} --> {}\n{}\n", i + 1, stamp(a), stamp(b), cue.text)?;
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(path).context("Choose a new subtitle filename.")?;
        Ok(())
    }

    /// Make non-overlapping display intervals, joining simultaneous subtitles on separate lines.
    pub fn caption_runs(&self) -> Vec<CaptionRun> {
        let mut changes: BTreeMap<u64, Vec<(usize, bool)>> = BTreeMap::new();
        for (i, cue) in self.captions.iter().enumerate().filter(|(_, cue)| cue.overlay.is_none()) {
            changes.entry(cue.range.start).or_default().push((i, true));
            changes.entry(cue.range.end).or_default().push((i, false));
        }
        let mut active = BTreeSet::<usize>::new();
        let mut runs = Vec::new();
        let mut start = 0;
        for (end, events) in changes {
            if start < end && !active.is_empty() {
                let text = active.iter().map(|&i| self.captions[i].text.as_str()).collect::<Vec<_>>().join("\n");
                runs.push(CaptionRun { range: Span { start, end }, text });
            }
            for (i, enter) in events {
                if enter { active.insert(i); } else { active.remove(&i); }
            }
            start = end;
        }
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::TICKS_PER_SECOND as S;

    #[test]
    fn overlay_titles_preserve_the_picture_timeline_and_stay_out_of_subtitles() -> Result<()> {
        let mut p = Project::default();
        p.color([70; 3], 4 * S)?;
        let range = Span { start: S, end: 3 * S };
        let style = OverlayStyle { position: TitlePosition::Top, size: TitleSize::Large, backing: TitleBacking::None, ..Default::default() };
        p.timed_text("Opening title".into(), range, Some(style))?;
        p.caption("Sous-titre".into(), range)?;
        assert_eq!(p.shots.len(), 1);
        assert_eq!(p.duration(), 4 * S);
        assert_eq!(p.caption_run_at(S).text, "Sous-titre");
        assert_eq!(p.caption_runs(), [CaptionRun { range, text: "Sous-titre".into() }]);
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("subtitles.srt");
        p.export_srt(&file)?;
        let srt = std::fs::read_to_string(file)?;
        assert!(srt.contains("Sous-titre") && !srt.contains("Opening title"));
        let part = p.slice(Span { start: 2 * S, end: 4 * S })?;
        assert_eq!(part.captions[0].range, Span { start: 0, end: S });
        assert_eq!(part.captions[0].overlay, Some(style));
        let saved = dir.path().join("edit.cvproj");
        p.save(&saved)?;
        assert_eq!(Project::load(&saved)?.captions, p.captions);
        let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&saved)?)?;
        legacy["captions"][0]["overlay"].as_object_mut().unwrap().remove("backing");
        std::fs::write(&saved, serde_json::to_vec(&legacy)?)?;
        let loaded = Project::load(&saved)?;
        assert_eq!(loaded.captions[0].overlay, Some(OverlayStyle { backing: TitleBacking::Black, ..style }));
        assert_eq!(loaded.captions[1], p.captions[1]);
        Ok(())
    }

    #[test]
    fn text_layout_defaults_round_trip_per_cue_and_reject_invalid_values() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("text-layout.cvproj");
        let mut project = Project::default();
        let span = Span { start: S, end: 3 * S };
        project.timed_text("Opening\nAnnouncement".into(), span, Some(OverlayStyle::default()))?;
        project.timed_text("Door closes".into(), span, Some(OverlayStyle::default()))?;
        project.caption("Café sur écran.\nWelcome to the café.".into(), span)?;
        project.save(&path)?;
        let old: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert!(old.get("caption_inset_percent").is_none());
        assert!(old["captions"][0]["overlay"].get("scale_percent").is_none());
        assert!(old["captions"][0]["overlay"].get("extra_padding_percent").is_none());
        let mut project = Project::load(&path)?;
        let legacy_srt = dir.path().join("legacy.srt");
        project.export_srt(&legacy_srt)?;
        assert_eq!(project.caption_inset_percent, DEFAULT_CAPTION_INSET_PERCENT);
        assert_eq!(project.captions[0].overlay, Some(OverlayStyle::default()));
        project.caption_inset_percent = 21;
        let top = OverlayStyle { position: TitlePosition::Top, scale_percent: 122, extra_padding_percent: 3, ..Default::default() };
        let middle = OverlayStyle { scale_percent: 86, backing: TitleBacking::None, ..Default::default() };
        project.captions[0].overlay = Some(top);
        project.captions[1].overlay = Some(middle);
        project.save(&path)?;
        let mut loaded = Project::load(&path)?;
        assert_eq!(loaded, project);
        let sliced = loaded.slice(Span { start: S, end: 2 * S })?;
        assert_eq!(sliced.caption_inset_percent, 21);
        assert_eq!(sliced.captions[0].overlay, Some(top));
        assert_eq!(sliced.captions[1].overlay, Some(middle));
        let exported = dir.path().join("adjusted.srt");
        loaded.export_srt(&exported)?;
        assert_eq!(std::fs::read(exported)?, std::fs::read(legacy_srt)?);

        loaded.caption_inset_percent = 26;
        assert!(loaded.validate().is_err());
        loaded.caption_inset_percent = 21;
        for style in [
            OverlayStyle { scale_percent: 49, ..top },
            OverlayStyle { scale_percent: 176, ..top },
            OverlayStyle { extra_padding_percent: 7, ..top },
        ] {
            assert!(loaded.timed_text("Invalid".into(), span, Some(style)).is_err());
            loaded.captions[0].overlay = Some(style);
            assert!(loaded.save(&path).is_err());
        }
        Ok(())
    }

    #[test]
    fn subtitle_size_defaults_for_legacy_projects_and_leaves_srt_bytes_unchanged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("source.srt");
        let cue_text = "Café sur écran.\nWelcome to the café.";
        let subrip = format!("1\n00:00:01,000 --> 00:00:02,600\n{cue_text}\n");
        let mut with_bom = vec![0xef, 0xbb, 0xbf];
        with_bom.extend_from_slice(subrip.as_bytes());
        std::fs::write(&input, with_bom)?;

        let mut project = Project::default();
        assert_eq!(project.import_srt(&input)?, 1);
        let legacy_path = dir.path().join("legacy.cvproj");
        project.save(&legacy_path)?;
        let legacy_file: serde_json::Value = serde_json::from_slice(&std::fs::read(&legacy_path)?)?;
        assert!(legacy_file.get("caption_size").is_none());

        let mut restored = Project::load(&legacy_path)?;
        assert_eq!(restored.caption_size, CaptionSize::Standard);
        assert_eq!(restored.captions, project.captions);
        let standard_srt = dir.path().join("standard.srt");
        restored.export_srt(&standard_srt)?;

        restored.caption_size = CaptionSize::Large;
        let large_path = dir.path().join("large.cvproj");
        restored.save(&large_path)?;
        let large = Project::load(&large_path)?;
        assert_eq!(large.caption_size, CaptionSize::Large);
        assert_eq!(large.captions, project.captions);
        assert_eq!(large.slice(Span { start: S, end: 2 * S })?.caption_size, CaptionSize::Large);

        let large_srt = dir.path().join("large.srt");
        large.export_srt(&large_srt)?;
        let bytes = std::fs::read(large_srt)?;
        assert_eq!(bytes, std::fs::read(standard_srt)?);
        assert!(!bytes.starts_with(&[0xef, 0xbb, 0xbf]));
        assert_eq!(parse_srt(std::str::from_utf8(&bytes)?)?, parse_srt(&subrip)?);
        Ok(())
    }

    #[test]
    fn captions_slice_join_and_round_trip_across_windows_text_formats() -> Result<()> {
        let original = "1\r\n00:00:01,000 --> 00:00:03,000\r\nFirst\r\n\r\n2\r\n00:00:02,000 --> 00:00:04,000\r\n二\r\n";
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(original.encode_utf16().flat_map(u16::to_le_bytes));
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("source.srt");
        std::fs::write(&input, bytes)?;
        let mut p = Project::default();
        assert_eq!(p.import_srt(&input)?, 2);
        assert_eq!(p.duration(), 4 * S);
        assert_eq!(p.caption_runs().iter().map(|r| &*r.text).collect::<Vec<_>>(), ["First", "First\n二", "二"]);
        for (at, start, end, text) in [
            (0, 0, S, ""), (S, S, 2 * S, "First"), (2 * S, 2 * S, 3 * S, "First\n二"),
            (3 * S, 3 * S, 4 * S, "二"), (4 * S, 4 * S, u64::MAX, ""),
        ] {
            assert_eq!(p.caption_run_at(at), CaptionRun { range: Span { start, end }, text: text.into() });
        }
        let window = p.slice(Span { start: 2 * S, end: 3 * S })?;
        assert_eq!(window.duration(), S);
        assert_eq!(window.caption_runs(), [CaptionRun { range: Span { start: 0, end: S }, text: "First\n二".into() }]);
        let output = dir.path().join("release.srt");
        p.export_srt(&output)?;
        assert!(p.export_srt(&output).is_err());
        assert_eq!(parse_srt(&std::fs::read_to_string(output)?)?, parse_srt(original)?);
        std::fs::write(&input, "00:00:00,000 --> 00:00:00,200\nGood\n\n2\nBAD\n")?;
        assert!(p.import_srt(&input).is_err());
        assert_eq!(p.captions.len(), 2);
        Ok(())
    }
}
