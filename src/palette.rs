use ratatui::style::Color;
use ratatui::widgets::BorderType;

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub header_fg: Color,
    pub border_fg: Color,
    pub border_type: BorderType,
    pub title_fg: Color,
    pub key_fg: Color,
    pub primary_fg: Color,
    pub secondary_fg: Color,
    pub muted_fg: Color,
    pub success_fg: Color,
    pub warning_fg: Color,
    pub danger_fg: Color,
    pub info_fg: Color,
    pub selection_bg: Color,
    pub selection_fg: Color,
    pub toast_bg: Color,
    pub toast_fg: Color,
}

pub(crate) const TUI_PALETTE: Palette = Palette {
    header_fg: Color::White,
    border_fg: Color::DarkGray,
    border_type: BorderType::Plain,
    title_fg: Color::Gray,
    key_fg: Color::Gray,
    primary_fg: Color::White,
    secondary_fg: Color::Gray,
    muted_fg: Color::DarkGray,
    success_fg: Color::White,
    warning_fg: Color::Gray,
    danger_fg: Color::Gray,
    info_fg: Color::White,
    selection_bg: Color::DarkGray,
    selection_fg: Color::White,
    toast_bg: Color::White,
    toast_fg: Color::Black,
};
