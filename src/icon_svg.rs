//! Iconify JSON resolution and SVG rendering, matching Iconify's own `iconToSVG` output.

use serde::Deserialize;
use std::collections::HashMap;

const MONO_NAMES: &[&str] = &[
    "currentcolor",
    "none",
    "transparent",
    "black",
    "white",
    "gray",
    "grey",
    "silver",
    "dimgray",
    "dimgrey",
    "darkgray",
    "darkgrey",
    "lightgray",
    "lightgrey",
    "gainsboro",
    "whitesmoke",
];

#[derive(Debug, Clone, PartialEq)]
pub struct IconRecord {
    pub prefix: String,
    pub name: String,
    pub body: String,
    pub width: i64,
    pub height: i64,
    pub left: i64,
    pub top: i64,
    pub rotate: i64,
    pub h_flip: bool,
    pub v_flip: bool,
}

// ---------------------------------------------------------------------------
// Number formatting
// ---------------------------------------------------------------------------

fn num(value: f64) -> String {
    if value == value.trunc() {
        return format!("{}", value as i64);
    }
    let text = format!("{value:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn format_scaled(number: f64, ratio: f64, precision: f64) -> String {
    let scaled = (number * ratio * precision - 1e-9).ceil() / precision;
    if scaled == scaled.trunc() {
        return format!("{}", scaled as i64);
    }
    let text = format!("{scaled:.10}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Width for a `1em` height, as Iconify's calculateSize does when only one axis is set.
fn em_width(ratio: f64) -> String {
    if ratio == 1.0 {
        return "1em".to_string();
    }
    format!("{}em", format_scaled(1.0, ratio, 100.0))
}

// ---------------------------------------------------------------------------
// SVG rendering
// ---------------------------------------------------------------------------

/// Moves `<defs>` out of a body so a transform wrapper does not hide them.
fn split_svg_defs(content: &str) -> (String, String) {
    let mut defs: Vec<String> = Vec::new();
    let mut content = content.to_string();
    loop {
        let Some(index) = content.find("<defs") else {
            break;
        };
        let Some(start) = content[index..].find('>').map(|i| i + index) else {
            break;
        };
        let Some(end) = content[start..].find("</defs").map(|i| i + start) else {
            break;
        };
        let Some(end_end) = content[end..].find('>').map(|i| i + end) else {
            break;
        };
        defs.push(content[start + 1..end].trim().to_string());
        content = format!("{}{}", content[..index].trim(), &content[end_end + 1..])
            .trim()
            .to_string();
    }
    (defs.concat(), content)
}

/// Builds an SVG the way Iconify's iconToSVG does, then applies the color.
pub fn icon_to_svg(icon: &IconRecord, color: Option<&str>) -> String {
    let mut left = icon.left as f64;
    let mut top = icon.top as f64;
    let mut width = if icon.width != 0 { icon.width as f64 } else { 16.0 };
    let mut height = if icon.height != 0 { icon.height as f64 } else { 16.0 };
    if width <= 0.0 {
        width = 16.0;
    }
    if height <= 0.0 {
        height = 16.0;
    }
    let mut rotate = icon.rotate;
    let mut transforms: Vec<String> = Vec::new();

    if icon.h_flip {
        if icon.v_flip {
            rotate += 2;
        } else {
            transforms.push(format!("translate({} {})", num(width + left), num(0.0 - top)));
            transforms.push("scale(-1 1)".to_string());
            top = 0.0;
            left = 0.0;
        }
    } else if icon.v_flip {
        transforms.push(format!("translate({} {})", num(0.0 - left), num(height + top)));
        transforms.push("scale(1 -1)".to_string());
        top = 0.0;
        left = 0.0;
    }

    rotate = rotate.rem_euclid(4);
    match rotate {
        1 => {
            let pivot = height / 2.0 + top;
            transforms.insert(0, format!("rotate(90 {} {})", num(pivot), num(pivot)));
        }
        2 => transforms.insert(
            0,
            format!(
                "rotate(180 {} {})",
                num(width / 2.0 + left),
                num(height / 2.0 + top)
            ),
        ),
        3 => {
            let pivot = width / 2.0 + left;
            transforms.insert(0, format!("rotate(-90 {} {})", num(pivot), num(pivot)));
        }
        _ => {}
    }

    if rotate % 2 == 1 {
        if left != top {
            std::mem::swap(&mut left, &mut top);
        }
        if width != height {
            std::mem::swap(&mut width, &mut height);
        }
    }

    let mut body = icon.body.clone();
    if !transforms.is_empty() {
        let (defs, content) = split_svg_defs(&body);
        let wrapped = format!("<g transform=\"{}\">{}</g>", transforms.join(" "), content);
        body = if defs.is_empty() {
            wrapped
        } else {
            format!("<defs>{defs}</defs>{wrapped}")
        };
    }

    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"1em\" viewBox=\"{} {} {} {}\">{}</svg>",
        em_width(width / height),
        num(left),
        num(top),
        num(width),
        num(height),
        body
    );
    match color {
        Some(color) if !color.is_empty() => svg.replace("currentColor", color),
        _ => svg,
    }
}

// ---------------------------------------------------------------------------
// IconifyJSON resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
struct RawProps {
    body: Option<String>,
    left: Option<f64>,
    top: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    rotate: Option<f64>,
    #[serde(rename = "hFlip")]
    h_flip: Option<bool>,
    #[serde(rename = "vFlip")]
    v_flip: Option<bool>,
    hidden: Option<bool>,
    parent: Option<String>,
}

/// One IconifyJSON icon set. Only the fields needed to resolve icons are read, so large sets stay small in memory.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct IconSet {
    prefix: Option<String>,
    icons: HashMap<String, RawProps>,
    aliases: HashMap<String, RawProps>,
    left: Option<f64>,
    top: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    rotate: Option<f64>,
    #[serde(rename = "hFlip")]
    h_flip: Option<bool>,
    #[serde(rename = "vFlip")]
    v_flip: Option<bool>,
    hidden: Option<bool>,
}

#[derive(Clone, Default)]
struct Props {
    left: Option<f64>,
    top: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    body: Option<String>,
    hidden: Option<bool>,
    rotate: i64,
    h_flip: bool,
    v_flip: bool,
}

fn as_int(value: Option<f64>, default: i64) -> i64 {
    value.map(|v| v as i64).unwrap_or(default)
}

impl From<&RawProps> for Props {
    fn from(raw: &RawProps) -> Self {
        Props {
            left: raw.left,
            top: raw.top,
            width: raw.width,
            height: raw.height,
            body: raw.body.clone(),
            hidden: raw.hidden,
            rotate: as_int(raw.rotate, 0),
            h_flip: raw.h_flip.unwrap_or(false),
            v_flip: raw.v_flip.unwrap_or(false),
        }
    }
}

/// Merges icon or alias data: child fields win, while rotations add up and flips toggle.
fn merge_props(parent: &Props, child: &Props) -> Props {
    Props {
        left: child.left.or(parent.left),
        top: child.top.or(parent.top),
        width: child.width.or(parent.width),
        height: child.height.or(parent.height),
        body: child.body.clone().or_else(|| parent.body.clone()),
        hidden: child.hidden.or(parent.hidden),
        rotate: (parent.rotate + child.rotate).rem_euclid(4),
        h_flip: parent.h_flip != child.h_flip,
        v_flip: parent.v_flip != child.v_flip,
    }
}

impl IconSet {
    fn defaults(&self) -> Props {
        Props {
            left: self.left,
            top: self.top,
            width: self.width,
            height: self.height,
            body: None,
            hidden: self.hidden,
            rotate: as_int(self.rotate, 0),
            h_flip: self.h_flip.unwrap_or(false),
            v_flip: self.v_flip.unwrap_or(false),
        }
    }
}

/// Resolves the alias chain of `name`: None for broken or cyclic aliases, empty for real icons.
fn resolve_chain(
    set: &IconSet,
    name: &str,
    memo: &mut HashMap<String, Option<Vec<String>>>,
) -> Option<Vec<String>> {
    if let Some(known) = memo.get(name) {
        return known.clone();
    }
    if set.icons.contains_key(name) {
        memo.insert(name.to_string(), Some(Vec::new()));
        return Some(Vec::new());
    }
    // Mark before walking the parent so an alias cycle stops instead of recursing forever.
    memo.insert(name.to_string(), None);
    let parent = set
        .aliases
        .get(name)
        .and_then(|alias| alias.parent.clone())
        .filter(|parent| !parent.is_empty())?;
    let parent_chain = resolve_chain(set, &parent, memo)?;
    let mut chain = vec![parent];
    chain.extend(parent_chain);
    memo.insert(name.to_string(), Some(chain.clone()));
    Some(chain)
}

/// Resolves one icon set, including alias transforms.
pub fn iter_icons(set: &IconSet, prefix_hint: &str) -> Vec<IconRecord> {
    if set.icons.is_empty() {
        return Vec::new();
    }
    let prefix = match set.prefix.as_deref() {
        Some(prefix) if !prefix.trim().is_empty() => prefix.trim().to_lowercase(),
        _ => prefix_hint.trim().to_lowercase(),
    };
    let defaults = set.defaults();

    let mut names: Vec<&String> = set.icons.keys().collect();
    names.sort();
    let mut alias_names: Vec<&String> = set
        .aliases
        .keys()
        .filter(|name| !set.icons.contains_key(*name))
        .collect();
    alias_names.sort();
    names.extend(alias_names);

    let mut memo: HashMap<String, Option<Vec<String>>> = HashMap::new();
    let mut records = Vec::new();
    for name in names {
        let Some(chain) = resolve_chain(set, name, &mut memo) else {
            continue;
        };
        let mut props = Props::default();
        for item_name in std::iter::once(name).chain(chain.iter()) {
            let source = set
                .icons
                .get(item_name.as_str())
                .or_else(|| set.aliases.get(item_name.as_str()));
            let source_props = source.map(Props::from).unwrap_or_default();
            props = merge_props(&source_props, &props);
        }
        props = merge_props(&defaults, &props);
        if props.hidden.unwrap_or(false) {
            continue;
        }
        let Some(body) = props.body.clone().filter(|body| !body.is_empty()) else {
            continue;
        };
        records.push(IconRecord {
            prefix: prefix.clone(),
            name: name.clone(),
            body,
            width: match as_int(props.width, 16) {
                0 => 16,
                value => value,
            },
            height: match as_int(props.height, 16) {
                0 => 16,
                value => value,
            },
            left: as_int(props.left, 0),
            top: as_int(props.top, 0),
            rotate: props.rotate.rem_euclid(4),
            h_flip: props.h_flip,
            v_flip: props.v_flip,
        });
    }
    records
}

// ---------------------------------------------------------------------------
// Color classification
// ---------------------------------------------------------------------------

fn channels_are_chromatic(red: f64, green: f64, blue: f64) -> bool {
    (red - green).abs() > 12.0 || (green - blue).abs() > 12.0 || (red - blue).abs() > 12.0
}

fn hex_is_chromatic(value: &str) -> bool {
    let channel = |text: &str| u8::from_str_radix(text, 16).map(f64::from).ok();
    let doubled = |c: char| channel(&format!("{c}{c}"));
    let chars: Vec<char> = value.chars().collect();
    let channels = match chars.len() {
        3 | 4 => (doubled(chars[0]), doubled(chars[1]), doubled(chars[2])),
        6 | 8 => (
            channel(&value[0..2]),
            channel(&value[2..4]),
            channel(&value[4..6]),
        ),
        _ => return false,
    };
    match channels {
        (Some(r), Some(g), Some(b)) => channels_are_chromatic(r, g, b),
        _ => false,
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn has_chromatic_hex(body: &str) -> bool {
    let mut rest = body;
    while let Some(index) = rest.find('#') {
        let after = &rest[index + 1..];
        let run: usize = after
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .map(char::len_utf8)
            .sum();
        // The regex #([0-9a-f]{3,8})\b only matches a whole run of 3-8 digits.
        let boundary = after[run..].chars().next().map_or(true, |c| !is_word_char(c));
        if (3..=8).contains(&run) && boundary && hex_is_chromatic(&after[..run]) {
            return true;
        }
        rest = after;
    }
    false
}

fn skip_ws(text: &str) -> &str {
    text.trim_start()
}

/// Reads a run of digits and dots.
fn take_number(text: &str) -> Option<(&str, &str)> {
    let end = text
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_digit() || *c == '.'))
        .map_or(text.len(), |(i, _)| i);
    (end > 0).then(|| (&text[..end], &text[end..]))
}

fn expect_char(text: &str, expected: char) -> Option<&str> {
    text.strip_prefix(expected)
}

/// Finds `name` followed by an optional `a` and `(`, returning the text after the parenthesis.
fn function_calls<'a>(lower: &'a str, name: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(index) = lower[from..].find(name) {
        let mut rest = &lower[from + index + name.len()..];
        if let Some(stripped) = rest.strip_prefix('a') {
            rest = stripped;
        }
        if let Some(inside) = rest.strip_prefix('(') {
            found.push(inside);
        }
        from += index + name.len();
    }
    found
}

fn has_chromatic_rgb(lower: &str) -> bool {
    function_calls(lower, "rgb").into_iter().any(|inside| {
        let parse = || -> Option<(f64, f64, f64)> {
            let (r, rest) = take_number(skip_ws(inside))?;
            let rest = expect_char(skip_ws(rest), ',')?;
            let (g, rest) = take_number(skip_ws(rest))?;
            let rest = expect_char(skip_ws(rest), ',')?;
            let (b, _) = take_number(skip_ws(rest))?;
            Some((r.parse().ok()?, g.parse().ok()?, b.parse().ok()?))
        };
        parse().is_some_and(|(r, g, b)| channels_are_chromatic(r, g, b))
    })
}

fn has_saturated_hsl(lower: &str) -> bool {
    function_calls(lower, "hsl").into_iter().any(|inside| {
        let parse = || -> Option<f64> {
            let (_, rest) = take_number(skip_ws(inside))?;
            let rest = expect_char(skip_ws(rest), ',')?;
            let (saturation, rest) = take_number(skip_ws(rest))?;
            expect_char(rest, '%')?;
            saturation.parse().ok()
        };
        parse().is_some_and(|saturation| saturation > 0.0)
    })
}

fn has_colored_paint_attribute(lower: &str) -> bool {
    for name in ["fill", "stroke", "stop-color", "flood-color", "color"] {
        let mut from = 0;
        while let Some(index) = lower[from..].find(name) {
            let rest = &lower[from + index + name.len()..];
            from += index + name.len();
            let Some(rest) = expect_char(skip_ws(rest), '=') else {
                continue;
            };
            let rest = skip_ws(rest);
            let Some(_) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                continue;
            };
            let value = &rest[1..];
            let end = value.find(|c| c == '"' || c == '\'').unwrap_or(value.len());
            let value = value[..end].trim();
            if value.is_empty() {
                continue;
            }
            if value.starts_with("#")
                || value.starts_with("rgb")
                || value.starts_with("hsl")
                || value.starts_with("url(")
                || value.starts_with("var(")
            {
                continue;
            }
            if !MONO_NAMES.contains(&value) {
                return true;
            }
        }
    }
    false
}

/// True when the icon paints a color other than black, white, gray, or currentColor.
pub fn is_colorful(body: &str) -> bool {
    if has_chromatic_hex(body) {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    has_chromatic_rgb(&lower) || has_saturated_hsl(&lower) || has_colored_paint_attribute(&lower)
}

// ---------------------------------------------------------------------------
// Status icons
// ---------------------------------------------------------------------------

pub fn download_icon_svg() -> String {
    concat!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"128\" height=\"128\" viewBox=\"0 0 128 128\">",
        "<rect width=\"128\" height=\"128\" rx=\"28\" fill=\"#1f6feb\"/>",
        "<path d=\"M64 28v48\" stroke=\"#fff\" stroke-width=\"8\" stroke-linecap=\"round\"/>",
        "<path d=\"M42 62l22 22 22-22\" fill=\"none\" stroke=\"#fff\" stroke-width=\"8\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
        "<path d=\"M36 100h56\" stroke=\"#fff\" stroke-width=\"8\" stroke-linecap=\"round\"/>",
        "</svg>"
    )
    .to_string()
}

pub fn progress_icon_svg(fraction: Option<f64>) -> String {
    let bar_width = match fraction {
        None => 18,
        Some(value) => ((88.0 * value.clamp(0.0, 1.0)).round() as i64).max(8),
    };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"128\" height=\"128\" viewBox=\"0 0 128 128\">\
<rect width=\"128\" height=\"128\" rx=\"28\" fill=\"#1c2333\"/>\
<rect x=\"20\" y=\"58\" width=\"88\" height=\"14\" rx=\"7\" fill=\"#2e3a4f\"/>\
<rect x=\"20\" y=\"58\" width=\"{bar_width}\" height=\"14\" rx=\"7\" fill=\"#4ea1ff\"/>\
</svg>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(body: &str) -> IconRecord {
        IconRecord {
            prefix: "t".into(),
            name: "x".into(),
            body: body.into(),
            width: 24,
            height: 24,
            left: 0,
            top: 0,
            rotate: 0,
            h_flip: false,
            v_flip: false,
        }
    }

    #[test]
    fn renders_plain_icon_and_applies_color() {
        let svg = icon_to_svg(&record("<path fill=\"currentColor\" d=\"M0 0\"/>"), Some("#ff0000"));
        assert_eq!(
            svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1em\" height=\"1em\" viewBox=\"0 0 24 24\"><path fill=\"#ff0000\" d=\"M0 0\"/></svg>"
        );
    }

    #[test]
    fn non_square_icons_scale_width() {
        let mut icon = record("<path/>");
        icon.width = 32;
        icon.height = 24;
        assert!(icon_to_svg(&icon, None).contains("width=\"1.34em\""));
    }

    #[test]
    fn flips_and_rotations_wrap_the_body() {
        let mut icon = record("<defs><linearGradient id=\"a\"/></defs><path/>");
        icon.h_flip = true;
        let svg = icon_to_svg(&icon, None);
        assert!(svg.contains("<defs><linearGradient id=\"a\"/></defs><g transform=\"translate(24 0) scale(-1 1)\"><path/></g>"));

        let mut rotated = record("<path/>");
        rotated.rotate = 1;
        assert!(icon_to_svg(&rotated, None).contains("<g transform=\"rotate(90 12 12)\"><path/></g>"));

        let mut both = record("<path/>");
        both.h_flip = true;
        both.v_flip = true;
        assert!(icon_to_svg(&both, None).contains("rotate(180 12 12)"));
    }

    fn parse_set(json: &str) -> IconSet {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn resolves_aliases_defaults_and_transforms() {
        let set = parse_set(
            r##"{
            "prefix": "demo",
            "width": 24, "height": 24,
            "icons": {"home": {"body": "<path d='h'/>"}, "wide": {"body": "<path/>", "width": 32}},
            "aliases": {
                "house": {"parent": "home"},
                "house-flip": {"parent": "house", "hFlip": true},
                "turned": {"parent": "home", "rotate": 1},
                "loop-a": {"parent": "loop-b"}, "loop-b": {"parent": "loop-a"},
                "orphan": {"parent": "missing"}
            }}"##,
        );
        let records = iter_icons(&set, "hint");
        let find = |name: &str| records.iter().find(|r| r.name == name);
        assert_eq!(find("home").unwrap().width, 24);
        assert_eq!(find("wide").unwrap().width, 32);
        assert_eq!(find("house").unwrap().body, "<path d='h'/>");
        assert!(find("house-flip").unwrap().h_flip);
        assert_eq!(find("turned").unwrap().rotate, 1);
        assert!(find("loop-a").is_none() && find("loop-b").is_none() && find("orphan").is_none());
        assert!(records.iter().all(|r| r.prefix == "demo"));
    }

    #[test]
    fn hidden_icons_and_prefix_fallback() {
        let set = parse_set(r#"{"icons": {"a": {"body": "<g/>", "hidden": true}, "b": {"body": "<g/>"}, "c": {"body": ""}}}"#);
        let records = iter_icons(&set, " Hint ");
        assert_eq!(records.len(), 1);
        assert_eq!((records[0].prefix.as_str(), records[0].name.as_str()), ("hint", "b"));
        assert_eq!(records[0].width, 16);
    }

    #[test]
    fn classifies_colorful_icons() {
        assert!(is_colorful("<path fill=\"#ff0000\"/>"));
        assert!(is_colorful("<path fill=\"#f00\"/>"));
        assert!(is_colorful("<path style=\"fill:rgb(255, 0, 0)\"/>"));
        assert!(is_colorful("<path fill=\"red\"/>"));
        assert!(is_colorful("<stop stop-color='orange'/>"));
        assert!(is_colorful("<path fill=\"hsl(120, 50%, 50%)\"/>"));
        assert!(!is_colorful("<path fill=\"currentColor\"/>"));
        assert!(!is_colorful("<path fill=\"#333\" stroke=\"#ffffff\"/>"));
        assert!(!is_colorful("<path fill=\"gray\"/>"));
        assert!(!is_colorful("<path fill=\"url(#a)\"/>"));
        assert!(!is_colorful("<path fill=\"hsl(0, 0%, 50%)\"/>"));
        // Hex runs that are not 3-8 digits wide are not colors.
        assert!(!is_colorful("<path d=\"#aaaaaaaaaa\"/>"));
        assert!(!is_colorful("<path fill-rule=\"evenodd\" d=\"M1 2\"/>"));
    }

    #[test]
    fn status_icons_scale_progress() {
        assert!(progress_icon_svg(None).contains("width=\"18\""));
        assert!(progress_icon_svg(Some(0.5)).contains("width=\"44\""));
        assert!(progress_icon_svg(Some(0.0)).contains("width=\"8\""));
        assert!(download_icon_svg().starts_with("<svg"));
    }
}
