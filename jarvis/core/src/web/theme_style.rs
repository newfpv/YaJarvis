//! Оформление темы сверх цветов: рамки, тени, кнопки, заголовки, фон. Только готовые варианты, поэтому
//! такую тему каталог ставит без вопросов: спрятать кнопку или подменить надпись она не может.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeStyle {
    /// Скругление кнопок и полей, 0–20 px. Нет — как в панели.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls_radius: Option<u8>,
    /// Рамка карточек, 0–4 px.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<u8>,
    /// `none`, `soft`, `deep`, `glow`, `hard`, `bevel`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub shadow: String,
    /// `flat`, `outline`, `gloss`, `bevel`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub buttons: String,
    /// `line`, `plate`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub headers: String,
    /// `compact`, `roomy`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub density: String,
    /// Непрозрачность карточек, 30–100 %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_opacity: Option<u8>,
    /// Фон страницы без обоев: `plain`, `gradient`, `dots`, `grid`, `lines`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub background: String,
    /// До двух цветов фона, `#rrggbb`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub background_colors: Vec<String>,
    /// Угол градиента и полос, 0–360.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_angle: Option<u16>,
    /// Как вписать обои: `contain`, `tile`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub wallpaper_fit: String,
    /// Размытие обоев, 0–30 px.
    #[serde(skip_serializing_if = "is_zero")]
    pub wallpaper_blur: u8,
    /// Без движения.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub still: bool,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

const CARDS: &str = "html:root body .view:not(.settings-list) :is(.card, .sec, .tg, .kpi, .np), \
    #view#view.settings-list .sec > .sec-b:not(:has(.sec)):not(dialog *)";
const BUTTONS: &str = "html:root body .btn:not(.ghost)";
const HEADERS: &str = "#view#view :is(.sec-h h2, .card > h2, .card-head h2)";
const RAISED: &str = "inset 1px 1px 0 rgb(255 255 255 / 0.5), inset -1px -1px 0 rgb(0 0 0 / 0.45)";
const PRESSED: &str = "inset 1px 1px 0 rgb(0 0 0 / 0.45), inset -1px -1px 0 rgb(255 255 255 / 0.5)";

impl ThemeStyle {
    /// Из файла темы. Неподходящее целиком — как будто оформления нет: сама тема от этого не пропадает.
    pub fn from_json(value: &serde_json::Value) -> Self {
        let mut style: Self = serde_json::from_value(value.clone()).unwrap_or_default();
        style.normalize();
        style
    }

    /// Незнакомый вариант из темы для будущей версии — как будто его нет, числа — в своих пределах.
    pub fn normalize(&mut self) {
        let known = |value: &mut String, allowed: &[&str]| {
            if !allowed.contains(&value.as_str()) { value.clear(); }
        };
        known(&mut self.shadow, &["none", "soft", "deep", "glow", "hard", "bevel"]);
        known(&mut self.buttons, &["flat", "outline", "gloss", "bevel"]);
        known(&mut self.headers, &["line", "plate"]);
        known(&mut self.density, &["compact", "roomy"]);
        known(&mut self.background, &["plain", "gradient", "dots", "grid", "lines"]);
        known(&mut self.wallpaper_fit, &["contain", "tile"]);
        self.controls_radius = self.controls_radius.map(|v| v.min(20));
        self.border = self.border.map(|v| v.min(4));
        self.card_opacity = self.card_opacity.map(|v| v.clamp(30, 100));
        self.background_angle = self.background_angle.map(|v| v.min(360));
        self.wallpaper_blur = self.wallpaper_blur.min(30);
        self.background_colors.retain(|c| is_hex(c));
        self.background_colors.truncate(2);
    }

    /// Правила обоев: размер, повтор, размытие.
    pub fn wallpaper_css(&self) -> String {
        let mut css = match self.wallpaper_fit.as_str() {
            "contain" => "background-size: contain; background-repeat: no-repeat; ".to_string(),
            "tile" => "background-size: auto; background-repeat: repeat; background-position: 0 0; ".to_string(),
            _ => "background-size: cover; background-repeat: no-repeat; ".to_string(),
        };
        if self.wallpaper_blur > 0 {
            // Размытие съедает края: картинка чуть больше экрана.
            css += &format!("filter: blur({0}px); inset: -{1}px; ", self.wallpaper_blur, u16::from(self.wallpaper_blur) * 2);
        }
        css
    }

    /// Всё остальное. `has_wallpaper` — обои важнее фона из настроек.
    pub fn css(&self, has_wallpaper: bool) -> String {
        let mut css = String::new();
        let mut rule = |selector: &str, body: &str| css.push_str(&format!("{selector} {{ {body} }}\n"));

        if let Some(r) = self.controls_radius {
            rule("#view#view", &format!("--pref-r: {r}px;"));
            rule(
                "html:root body :is(.btn, .ib, select, textarea, .seg, .section-pills, .device-status, .side .nav a, .side .navbtn, \
                 input:not([type=checkbox], [type=radio], [type=range], [type=color], [type=file], [type=search]))",
                &format!("border-radius: {r}px;"),
            );
            rule("html:root body :is(.seg, .section-pills) :is(button, .seg-pill)", &format!("border-radius: {}px;", r.saturating_sub(2)));
            if r <= 4 {
                rule("html:root body .sw .tr, html:root body .sw .tr::after", &format!("border-radius: {r}px;"));
            }
        }
        if let Some(n) = self.border {
            let color = if n >= 2 { " border-color: var(--line2);" } else { "" };
            rule(CARDS, &format!("border-width: {n}px; border-style: solid;{color}"));
        }
        match self.shadow.as_str() {
            "none" => rule(CARDS, "box-shadow: none;"),
            "soft" => rule(CARDS, "box-shadow: 0 10px 28px -14px rgb(0 0 0 / 0.4);"),
            "deep" => rule(CARDS, "box-shadow: 0 22px 50px -16px rgb(0 0 0 / 0.7), 0 2px 6px rgb(0 0 0 / 0.18);"),
            "glow" => rule(CARDS, "box-shadow: 0 0 0 1px color-mix(in srgb, var(--acc) 40%, transparent), 0 0 28px -6px color-mix(in srgb, var(--acc) 60%, transparent);"),
            "hard" => rule(CARDS, "box-shadow: 5px 5px 0 var(--line3);"),
            "bevel" => rule(CARDS, &format!("box-shadow: {RAISED};")),
            _ => {}
        }
        match self.buttons.as_str() {
            "flat" => rule(BUTTONS, "border-color: transparent; box-shadow: none;"),
            "outline" => {
                rule(BUTTONS, "background: transparent; border-color: var(--line3); box-shadow: none;");
                rule("html:root body .btn.primary", "background: transparent; border-color: var(--acc); color: var(--acc-ink);");
            }
            "gloss" => rule(BUTTONS, "background-image: linear-gradient(180deg, rgb(255 255 255 / 0.22), rgb(255 255 255 / 0.04) 48%, rgb(0 0 0 / 0.14));"),
            "bevel" => {
                rule(BUTTONS, &format!("border-color: transparent; box-shadow: {RAISED};"));
                rule("html:root body .btn:not(.ghost):active", &format!("box-shadow: {PRESSED}; transform: none;"));
            }
            _ => {}
        }
        match self.headers.as_str() {
            "line" => rule(HEADERS, "border-bottom: 2px solid var(--acc); padding-bottom: 5px;"),
            "plate" => rule(HEADERS, "background: linear-gradient(90deg, var(--acc), color-mix(in srgb, var(--acc) 78%, var(--card))); color: var(--on-acc); padding: 5px 12px; border-radius: min(var(--pref-r, 8px), 10px); text-shadow: none;"),
            _ => {}
        }
        match self.density.as_str() {
            "compact" => {
                rule("#view#view", "--space: 10px; --pad: 12px; --pref-space: 14px;");
                rule("#view#view .sec-b > :not(.hidden, .seg)", "padding-block: 7px;");
                rule("#view#view .sec-b > .f", "min-height: 44px; align-content: center;");
                // На телефоне мелкие кнопки не нажать.
                rule("@media (min-width: 861px)", "#view#view { --pref-h: 30px; }");
            }
            "roomy" => {
                rule("#view#view", "--space: 24px; --pad: 28px; --pref-space: 32px; --pref-h: 42px;");
                rule("#view#view .sec-b > :not(.hidden, .seg)", "padding-block: 16px;");
                rule("#view#view .sec-b > .f", "min-height: 72px; align-content: center;");
            }
            _ => {}
        }
        if !has_wallpaper {
            let color = |i: usize, fallback: &str| self.background_colors.get(i).cloned().unwrap_or_else(|| fallback.to_string());
            let ink = || color(0, "color-mix(in srgb, var(--fg) 13%, transparent)");
            let angle = self.background_angle.unwrap_or(135);
            let background = match self.background.as_str() {
                "plain" => "none".to_string(),
                "gradient" => format!("linear-gradient({angle}deg, {}, {})", color(0, "color-mix(in srgb, var(--acc) 34%, var(--bg0))"), color(1, "var(--bg0)")),
                "dots" => format!("radial-gradient({} 1.3px, transparent 1.6px) 0 0 / 22px 22px", ink()),
                "grid" => format!("linear-gradient({0} 1px, transparent 1px) 0 0 / 32px 32px, linear-gradient(90deg, {0} 1px, transparent 1px) 0 0 / 32px 32px", ink()),
                "lines" => format!("repeating-linear-gradient({angle}deg, {} 0 1px, transparent 1px 14px)", ink()),
                _ => String::new(),
            };
            if !background.is_empty() {
                rule("html:root body::before", &format!("background: {background}; opacity: 1;"));
            }
        }
        if self.still {
            // Кружок загрузки крутится по-прежнему: без него непонятно, что панель занята.
            rule(
                "html:root *:not(.spin), html:root *::before, html:root *::after",
                "animation-duration: 0.01ms !important; animation-iteration-count: 1 !important; transition-duration: 0.01ms !important;",
            );
        }
        css
    }
}

fn is_hex(color: &str) -> bool {
    color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::ThemeStyle;

    fn style(json: &str) -> ThemeStyle {
        let mut style: ThemeStyle = serde_json::from_str(json).unwrap();
        style.normalize();
        style
    }

    #[test]
    fn unknown_values_are_ignored_and_numbers_are_clamped() {
        let s = style(r##"{"shadow":"laser","buttons":"} body { display: none","controls_radius":99,"border":9,"card_opacity":3,
            "background":"gradient","background_colors":["#12ab34","red; } * { color: red","#zzzzzz","#ffffff","#000000"],
            "background_angle":999,"wallpaper_blur":200,"new_option":true}"##);
        assert_eq!((s.shadow.as_str(), s.buttons.as_str()), ("", ""));
        assert_eq!((s.controls_radius, s.border, s.card_opacity, s.background_angle, s.wallpaper_blur), (Some(20), Some(4), Some(30), Some(360), 30));
        assert_eq!(s.background_colors, ["#12ab34", "#ffffff"]);
        assert!(s.css(false).contains("linear-gradient(360deg, #12ab34, #ffffff)"));
        assert!(!s.css(false).contains("display: none"));
    }

    #[test]
    fn empty_style_changes_nothing() {
        let s = ThemeStyle::default();
        assert_eq!(s.css(false), "");
        assert_eq!(serde_json::to_string(&s).unwrap(), "{}");
        assert_eq!(ThemeStyle::from_json(&serde_json::Value::Null), s);
        assert_eq!(ThemeStyle::from_json(&serde_json::json!({"border": "толстая"})), s);
        assert!(s.wallpaper_css().contains("cover"));
    }

    #[test]
    fn wallpaper_wins_over_the_background() {
        let s = style(r#"{"background":"dots","wallpaper_fit":"tile","wallpaper_blur":6}"#);
        assert!(s.css(false).contains("radial-gradient") && !s.css(true).contains("radial-gradient"));
        assert!(s.wallpaper_css().contains("repeat: repeat") && s.wallpaper_css().contains("blur(6px)"));
    }

    /// Каждый вариант даёт правила с парными скобками: оборванное правило съело бы следующие.
    #[test]
    fn every_option_gives_balanced_css() {
        for (field, values) in [
            ("shadow", &["none", "soft", "deep", "glow", "hard", "bevel"][..]), ("buttons", &["flat", "outline", "gloss", "bevel"]),
            ("headers", &["line", "plate"]), ("density", &["compact", "roomy"]), ("background", &["plain", "gradient", "dots", "grid", "lines"]),
        ] {
            for value in values {
                let css = style(&format!(r#"{{"{field}":"{value}"}}"#)).css(false);
                assert!(!css.is_empty(), "{field}: {value}");
                assert_eq!(css.matches('{').count(), css.matches('}').count(), "{css}");
                assert_eq!(css.matches('(').count(), css.matches(')').count(), "{css}");
            }
        }
        for one in [r#"{"controls_radius":0}"#, r#"{"border":3}"#, r#"{"still":true}"#] {
            assert!(!style(one).css(true).is_empty(), "{one}");
        }
    }
}
