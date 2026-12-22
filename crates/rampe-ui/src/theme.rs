use gpui_kit::{
    App,
    component::{Theme, ThemeConfig, ThemeMode},
};
use std::rc::Rc;

/// Installs Rampe's colours. Call after `gpui_kit::init`.
pub fn install(cx: &mut App) {
    let [light, dark] = [
        include_str!("../themes/light.json"),
        include_str!("../themes/dark.json"),
    ]
    .map(|json| {
        let mut theme: ThemeConfig = serde_json::from_str(json).expect("bundled theme is valid");
        // macOS draws its own system font. Elsewhere take Inter, the closest to it.
        if cfg!(target_os = "linux")
            && cx
                .text_system()
                .all_font_names()
                .iter()
                .any(|n| n == "Inter")
        {
            theme.font_family = Some("Inter".into());
        }
        Rc::new(theme)
    });
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
    });
    let mode = Theme::global(cx).mode;
    Theme::change(mode, None, cx);
}

/// `RAMPE_APPEARANCE=light|dark` wins over the system. For screenshots without a desktop.
pub fn forced() -> Option<ThemeMode> {
    match std::env::var("RAMPE_APPEARANCE").ok()?.as_str() {
        "light" => Some(ThemeMode::Light),
        "dark" => Some(ThemeMode::Dark),
        _ => None,
    }
}
