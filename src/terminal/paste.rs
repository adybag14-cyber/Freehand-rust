use crate::{content::Content, session::Session, settings};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use reedline::{EditCommand, EditMode, PromptEditMode, ReedlineEvent, ReedlineRawEvent};
use serde_json::json;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub struct Keys {
    pub inner: Box<dyn EditMode>,
    pub session: PathBuf,
    pub last_escape: Option<std::time::Instant>,
}
impl EditMode for Keys {
    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }
    fn parse_event(&mut self, raw: ReedlineRawEvent) -> ReedlineEvent {
        let event: Event = raw.into();
        if let Event::Key(k) = &event
            && k.code == KeyCode::Char('?')
        {
            return ReedlineEvent::ExecuteHostCommand("/?key".into());
        }
        if let Event::Key(k) = &event {
            if k.code == KeyCode::Esc {
                let now = std::time::Instant::now();
                let double = self
                    .last_escape
                    .replace(now)
                    .is_some_and(|t| now.duration_since(t).as_millis() < 550);
                if double {
                    self.last_escape = None;
                    return ReedlineEvent::ExecuteHostCommand("/rewind".into());
                }
            } else {
                self.last_escape = None
            }
        }
        if let Event::Key(k) = &event
            && k.modifiers == KeyModifiers::CONTROL
            && k.code == KeyCode::Char('v')
            && let Ok(mut cb) = arboard::Clipboard::new()
        {
            if let Ok(img) = cb.get_image()
                && let Ok(path) = image_file(&self.session, img)
            {
                return ReedlineEvent::Edit(vec![EditCommand::InsertString(format!(
                    " {} ",
                    shell_words::quote(&path.to_string_lossy().replace('\\', "/"))
                ))]);
            }
            if let Ok(text) = cb.get_text() {
                return ReedlineEvent::Edit(vec![EditCommand::InsertString(text)]);
            }
        }
        self.inner
            .parse_event(ReedlineRawEvent::try_from(event).expect("a normalized key event"))
    }
}
fn image_file(session: &Path, img: arboard::ImageData<'_>) -> Result<PathBuf> {
    ensure!(
        img.width > 0 && img.height > 0 && img.bytes.len() <= 64 * 1024 * 1024,
        "clipboard image too large"
    );
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(
            &mut bytes,
            u32::try_from(img.width)?,
            u32::try_from(img.height)?,
        );
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&img.bytes)?;
    }
    let dest = session
        .join("attachments")
        .join(format!("paste-{}.png", uuid::Uuid::new_v4()));
    settings::write(&dest, &bytes)?;
    Ok(dest)
}
pub fn attachments(s: &Session, text: &str) -> Result<Content> {
    let mut blocks = vec![json!({"type":"text","text":text})];
    let normalized = text.replace('\\', "/");
    let words = shell_words::split(&normalized).unwrap_or_default();
    for word in words {
        let path = Path::new(word.trim_start_matches('@'));
        let mime = match path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => continue,
        };
        let path = s.cwd.join(path);
        if !path.is_file() {
            continue;
        }
        let f = fs::File::open(&path)?;
        ensure!(f.metadata()?.is_file(), "not a regular file");
        let mut raw = Vec::new();
        f.take(4_000_001).read_to_end(&mut raw)?;
        ensure!(raw.len() <= 4_000_000, "image is larger than 4 MB");
        blocks.push(json!({"type":"image","mimeType":mime,"data":STANDARD.encode(raw)}));
    }
    Content::parse(&json!(blocks)).context("read image attachments")
}
