use crossterm::style::Color;
use reedline::{DefaultPrompt, Prompt, PromptEditMode, PromptHistorySearch};
use std::borrow::Cow;
pub struct Palette {
    pub base: DefaultPrompt,
    pub light: bool,
}
impl Prompt for Palette {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        self.base.render_prompt_left()
    }
    fn render_prompt_right(&self) -> Cow<'_, str> {
        self.base.render_prompt_right()
    }
    fn render_prompt_indicator(&self, mode: PromptEditMode) -> Cow<'_, str> {
        self.base.render_prompt_indicator(mode)
    }
    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        self.base.render_prompt_multiline_indicator()
    }
    fn render_prompt_history_search_indicator(&self, s: PromptHistorySearch) -> Cow<'_, str> {
        self.base.render_prompt_history_search_indicator(s)
    }
    fn get_prompt_color(&self) -> Color {
        if self.light {
            Color::DarkBlue
        } else {
            Color::Cyan
        }
    }
    fn get_prompt_right_color(&self) -> Color {
        if self.light {
            Color::DarkGrey
        } else {
            Color::Grey
        }
    }
    fn get_indicator_color(&self) -> Color {
        if self.light {
            Color::DarkGreen
        } else {
            Color::Green
        }
    }
}
