//! PRODUCT.md asks for WCAG AA contrast. These tests read the theme colours from
//! `src/theme.css` and check every text/background pair the interface uses, plus the places
//! where a colour is written twice.

use std::collections::BTreeMap;
use std::path::Path;

const THEMES: [&str; 6] = ["daylight", "midnight", "darkroom", "fjord", "paper", "graphite"];
const AA_TEXT: f64 = 4.5;

/// The line endings are the ones of the checkout (CRLF on some Windows machines), so read them as LF.
fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n")
}

/// The `--name: value` tokens of the block that follows `selector`.
fn tokens(css: &str, selector: &str) -> BTreeMap<String, String> {
    let start = css.find(selector).unwrap_or_else(|| panic!("no `{selector}`"));
    css[start..]
        .split('}')
        .next()
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("--")?.trim_end_matches(';').split_once(": "))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn theme(css: &str, name: &str) -> BTreeMap<String, String> {
    tokens(css, &format!(":root[data-theme=\"{name}\"] {{"))
}

type Rgb = [f64; 3];

fn hex(value: &str) -> Rgb {
    assert!(value.len() == 7 && value.starts_with('#'), "not a #rrggbb colour: {value}");
    [1, 3, 5].map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap() as f64)
}

/// `rgba(r, g, b, a)` painted on `below`.
fn over(rgba: &str, below: Rgb) -> Rgb {
    let inner = rgba.strip_prefix("rgba(").unwrap().strip_suffix(')').unwrap();
    let v: Vec<f64> = inner.split(',').map(|x| x.trim().parse().unwrap()).collect();
    [0, 1, 2].map(|i| v[i] * v[3] + below[i] * (1.0 - v[3]))
}

fn luminance(c: Rgb) -> f64 {
    let [r, g, b] = c.map(|x| x / 255.0).map(|x| if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn text_meets_aa_in_every_theme() {
    assert!((contrast(hex("#000000"), hex("#ffffff")) - 21.0).abs() < 0.01);
    let css = read("theme.css");
    assert_eq!(css.matches(":root[data-theme=\"").count(), THEMES.len(), "a theme is not checked");
    let hover_factor = primary_hover_brightness();
    let mut low = Vec::new();
    for name in THEMES {
        let t = theme(&css, name);
        let c = |token: &str| hex(&t[token]);
        let (bg, surface) = (c("bg"), c("surface"));
        let on_soft = over(&t["soft"], surface);
        let white = hex("#ffffff");
        let pairs = [
            ("text on bg", c("text"), bg),
            ("text on surface", c("text"), surface),
            ("text on border (plain badge)", c("text"), c("border")),
            ("text on soft (example)", c("text"), on_soft),
            ("muted on bg", c("muted"), bg),
            ("muted on surface", c("muted"), surface),
            ("accent-text on bg (group title)", c("accent-text"), bg),
            ("accent-text on surface (group title)", c("accent-text"), surface),
            ("accent-text on soft (active tab)", c("accent-text"), on_soft),
            ("on-accent on accent (primary button)", c("on-accent"), c("accent")),
            (
                "on-accent on hovered accent",
                c("on-accent").map(|x| x * hover_factor),
                c("accent").map(|x| x * hover_factor),
            ),
            ("text on hover over bg", c("text"), over(&t["hover"], bg)),
            ("text on hover over surface", c("text"), over(&t["hover"], surface)),
            ("ok on surface (lane health)", c("ok"), surface),
            ("warn on bg (failed run)", c("warn"), bg),
            ("warn on surface (lane health)", c("warn"), surface),
            ("on-ok on ok (badge)", c("on-ok"), c("ok")),
            ("on-warn on warn (badge)", c("on-warn"), c("warn")),
            ("white on flow-drive (badge)", white, c("flow-drive")),
            ("white on flow-photos (badge)", white, c("flow-photos")),
            ("white on flow-folder (badge)", white, c("flow-folder")),
        ];
        for (what, front, back) in pairs {
            let ratio = contrast(front, back);
            if ratio < AA_TEXT {
                low.push(format!("{name}: {what} = {ratio:.2}"));
            }
        }
    }
    assert!(low.is_empty(), "below {AA_TEXT}:\n{}", low.join("\n"));
}

/// The `filter: brightness(x)` of the hovered primary button; it dims its text as well.
fn primary_hover_brightness() -> f64 {
    let css = read("App.css");
    let rule = css.split("button.primary:hover").nth(1).unwrap().split('}').next().unwrap();
    let factor = rule.split("brightness(").nth(1).unwrap().split(')').next().unwrap();
    let factor = factor.parse().unwrap();
    assert!(factor <= 1.0, "a lighter hover would need clamping here");
    factor
}

/// The pairs above only hold while App.css uses the tokens for what they are made for.
#[test]
fn component_styles_use_the_text_tokens() {
    let css = read("App.css");
    let mut white = Vec::new();
    for rule in css.split('}') {
        let (selector, body) = rule.split_once('{').unwrap_or((rule, ""));
        let selector = selector.lines().last().unwrap_or("").trim();
        for line in body.lines().map(str::trim) {
            assert_ne!(line, "color: var(--accent);", "{selector}: use --accent-text");
            if line.contains(": #") {
                assert_eq!(line, "color: #fff;", "{selector}: raw colour");
                white.push(selector.to_string());
            }
        }
    }
    assert_eq!(white, [".badge.drive", ".badge.photos", ".badge.folder"]);
}

#[test]
fn copied_colours_agree() {
    let css = read("theme.css");
    // The first frame in an OS dark mode uses its own copy of Midnight.
    assert_eq!(theme(&css, "midnight"), tokens(&css, ":root:not([data-theme]) {"));

    // The "System" swatch shows Daylight and Midnight, half each.
    let (day, night) = (theme(&css, "daylight"), theme(&css, "midnight"));
    let system = read("theme.ts");
    for token in ["bg", "surface", "accent", "text"] {
        let half = format!("{token}: split(\"{}\", \"{}\")", day[token], night[token]);
        assert!(system.contains(&half), "system: theme.ts has no `{half}`");
    }

    // Each theme fills the same tokens, and its picker swatch shows its own colours.
    let picker = read("theme.ts");
    let names = theme(&css, THEMES[0]).into_keys().collect::<Vec<_>>();
    for name in THEMES {
        let t = theme(&css, name);
        assert_eq!(t.keys().cloned().collect::<Vec<_>>(), names, "{name}");
        let swatch = format!(
            "swatch: {{ bg: \"{}\", surface: \"{}\", accent: \"{}\", text: \"{}\" }}",
            t["bg"], t["surface"], t["accent"], t["text"]
        );
        assert!(picker.contains(&swatch), "{name}: theme.ts has no `{swatch}`");
    }
}
