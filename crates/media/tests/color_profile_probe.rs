use anyhow::{Context, Result};
use cv_core::editor::Project;
use cv_media::editor::{render, RenderControl};
use std::path::PathBuf;

#[test]
#[ignore = "renders a saved QA project in an isolated local folder"]
fn probe_saved_editor_output() -> Result<()> {
    let source = std::env::var_os("CLIPVAULT_COLOR_QA_PROJECT").map(PathBuf::from).context("QA project")?;
    let destination = std::env::var_os("CLIPVAULT_COLOR_QA_OUTPUT").map(PathBuf::from).context("QA output")?;
    if let Ok(mode) = std::env::var("CLIPVAULT_COLOR_QA_SHARE") {
        use cv_media::export::{export, ExportJob, VideoOut};
        let video = if mode == "copy" { VideoOut::Copy } else { VideoOut::Reencode { kbps: 6000, max_height: 180 } };
        export(&ExportJob { source, range: Some((0.0, 1.0)), gains: Vec::new(), video, audio_kbps: 160, start_ms: None },
            &destination, &mut |_| {}, &std::sync::atomic::AtomicBool::new(false))?;
        return Ok(());
    }
    if std::env::var_os("CLIPVAULT_COLOR_QA_COPY").is_some() {
        use cv_media::cut::{cut, CutSource};
        cut(
            &[CutSource { path: source, from_s: 0.0, to_s: Some(1.0) }],
            &destination, None, &mut |_| {}, &std::sync::atomic::AtomicBool::new(false),
        )?;
        return Ok(());
    }
    render(&Project::load(&source)?, &destination, &RenderControl::default())
}
