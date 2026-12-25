//! Engine-agnostic zero-latency `RTXTTHK1` text hook dictionary for CMVS/CVNS.
//!
//! Binary layout:
//! - Header (16 bytes):
//!   - `magic`: `b"RTXTTHK1"` (8 bytes)
//!   - `version`: `u32` LE (`== 1`)
//!   - `flags`: `u32` LE (`bit 0 = font_priority`)
//! - 3 sections in order: `speakers`, `by_id`, `by_text`.
//!   Each section starts with `count: u32` LE (`<= 2_000_000`), followed by
//!   `count` pairs of `(key_len: u32 LE, key_utf8, val_len: u32 LE, val_utf8)`
//!   where each string is `<= 1_048_576` bytes. Total payload `<= 64 MiB` with
//!   no trailing bytes.
use cmvs_core::{TextEncoding, TextHookProvider};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

pub const TEXT_HOOK_MAGIC: &[u8; 8] = b"RTXTTHK1";
pub const TEXT_HOOK_VERSION: u32 = 1;
pub const TEXT_HOOK_FLAG_FONT_PRIORITY: u32 = 1 << 0;

const MAX_TEXT_HOOK_BYTES: usize = 64 * 1024 * 1024;
const MAX_SECTION_ENTRIES: usize = 2_000_000;
const MAX_STRING_BYTES: usize = 1_048_576;

const SPEAKER_PREFIX: char = '\u{3010}'; // 【
const SPEAKER_SUFFIX: char = '\u{3011}'; // 】

#[derive(Clone, Debug, Default)]
pub struct TextHook {
    active: bool,
    font_priority: bool,
    speakers: HashMap<String, String>,
    by_id: HashMap<String, String>,
    by_text: HashMap<String, String>,
    translated_values: HashSet<String>,
}

impl TextHook {
    /// Strictly parses and validates an `RTXTTHK1` binary dictionary payload.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 28 || bytes.len() > MAX_TEXT_HOOK_BYTES {
            return Err(format!(
                "RTXTTHK1 payload size {} is out of bounds",
                bytes.len()
            ));
        }
        if &bytes[..8] != TEXT_HOOK_MAGIC {
            return Err("RTXTTHK1 has invalid magic".to_owned());
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().expect("4-byte version"));
        if version != TEXT_HOOK_VERSION {
            return Err(format!("RTXTTHK1 unsupported version {version}"));
        }
        let flags = u32::from_le_bytes(bytes[12..16].try_into().expect("4-byte flags"));
        let font_priority = (flags & TEXT_HOOK_FLAG_FONT_PRIORITY) != 0;

        let mut pos = 16usize;
        let speakers = read_section(bytes, &mut pos, "speakers")?;
        let by_id = read_section(bytes, &mut pos, "by_id")?;
        let by_text = read_section(bytes, &mut pos, "by_text")?;
        if pos != bytes.len() {
            return Err(format!(
                "RTXTTHK1 has {} trailing bytes",
                bytes.len() - pos
            ));
        }

        let mut translated_values = HashSet::new();
        for map in [&speakers, &by_id, &by_text] {
            for (key, value) in map {
                if !value.is_empty() && value != key {
                    record_translated_value(&mut translated_values, value);
                }
            }
        }
        let active = !speakers.is_empty() || !by_id.is_empty() || !by_text.is_empty();
        Ok(Self {
            active,
            font_priority,
            speakers,
            by_id,
            by_text,
            translated_values,
        })
    }

    /// Encodes a valid `RTXTTHK1` binary payload.
    pub fn encode(
        font_priority: bool,
        speakers: &[(&str, &str)],
        by_id: &[(&str, &str)],
        by_text: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(TEXT_HOOK_MAGIC);
        out.extend_from_slice(&TEXT_HOOK_VERSION.to_le_bytes());
        let flags = if font_priority {
            TEXT_HOOK_FLAG_FONT_PRIORITY
        } else {
            0
        };
        out.extend_from_slice(&flags.to_le_bytes());
        for section in [speakers, by_id, by_text] {
            out.extend_from_slice(&(section.len() as u32).to_le_bytes());
            for &(key, val) in section {
                out.extend_from_slice(&(key.len() as u32).to_le_bytes());
                out.extend_from_slice(key.as_bytes());
                out.extend_from_slice(&(val.len() as u32).to_le_bytes());
                out.extend_from_slice(val.as_bytes());
            }
        }
        out
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn font_priority(&self) -> bool {
        self.font_priority
    }

    pub fn resolve_id(&self, id: &str) -> Option<&str> {
        if !self.active {
            return None;
        }
        self.by_id.get(id).map(String::as_str)
    }

    /// Resolves decoded display text following the CMVS resolution order.
    pub fn resolve_text_str(&self, text: &str) -> Option<String> {
        if !self.active || text.is_empty() {
            return None;
        }
        let resolved = self
            .resolve_whole(text, false)
            .or_else(|| self.resolve_multiline(text))?;
        finalize_translation(text, resolved)
    }

    /// Resolves a decoded speaker name (`speakers` prioritized over `by_text`).
    pub fn resolve_speaker_str(&self, name: &str) -> Option<String> {
        if !self.active || name.is_empty() {
            return None;
        }
        let resolved = self.resolve_whole(name, true)?;
        finalize_translation(name, resolved)
    }

    fn is_already_translated(&self, text: &str) -> bool {
        !text.is_empty() && self.translated_values.contains(text)
    }

    fn lookup_direct(&self, key: &str, speaker_first: bool) -> Option<&str> {
        if key.is_empty() || self.is_already_translated(key) {
            return None;
        }
        let found = if speaker_first {
            self.speakers.get(key).or_else(|| self.by_text.get(key))
        } else {
            self.by_text.get(key).or_else(|| self.speakers.get(key))
        }?;
        (!found.is_empty() && found != key).then_some(found.as_str())
    }

    fn lookup_with_crlf(&self, key: &str, speaker_first: bool) -> Option<&str> {
        if let Some(mapped) = self.lookup_direct(key, speaker_first) {
            return Some(mapped);
        }
        if key.contains("\r\n") {
            let normalized = key.replace("\r\n", "\n");
            if let Some(mapped) = self.lookup_direct(&normalized, speaker_first) {
                return Some(mapped);
            }
        }
        None
    }

    fn lookup_speaker_brackets(&self, candidate: &str) -> Option<String> {
        let inner = strip_speaker_brackets(candidate)?;
        if inner.is_empty() || self.is_already_translated(inner) {
            return None;
        }
        if let Some(mapped) = self
            .speakers
            .get(inner)
            .or_else(|| self.by_text.get(inner))
            .filter(|v| !v.is_empty() && v.as_str() != inner)
        {
            return Some(format!("{SPEAKER_PREFIX}{mapped}{SPEAKER_SUFFIX}"));
        }
        let (lead, trimmed, trail) = split_outer_whitespace(inner);
        if !trimmed.is_empty() && trimmed != inner && !self.is_already_translated(trimmed)
            && let Some(mapped) = self
                .speakers
                .get(trimmed)
                .or_else(|| self.by_text.get(trimmed))
                .filter(|v| !v.is_empty() && v.as_str() != trimmed)
        {
            return Some(format!(
                "{SPEAKER_PREFIX}{lead}{mapped}{trail}{SPEAKER_SUFFIX}"
            ));
        }
        None
    }

    fn resolve_whole(&self, text: &str, speaker_first: bool) -> Option<String> {
        if text.is_empty() || self.is_already_translated(text) {
            return None;
        }
        // 1. Exact by_text / speakers -> 2. \r\n normalized
        if let Some(mapped) = self.lookup_with_crlf(text, speaker_first) {
            return Some(mapped.to_owned());
        }

        // 3. Leading/trailing whitespace & \u{3000} preservation
        let (lead_ws, trimmed, trail_ws) = split_outer_whitespace(text);
        if trimmed.is_empty() || self.is_already_translated(trimmed) {
            return None;
        }
        if trimmed != text
            && let Some(mapped) = self.lookup_with_crlf(trimmed, speaker_first)
        {
            return Some(format!("{lead_ws}{mapped}{trail_ws}"));
        }

        // 4. 【speaker】 wrapper
        if let Some(mapped) = self.lookup_speaker_brackets(trimmed) {
            return Some(format!("{lead_ws}{mapped}{trail_ws}"));
        }

        // 5. Preserve leading/trailing CMVS control escapes (\c, \t, \wc, \ws, \n)
        let (lead_ctrl, core, trail_ctrl) = peel_cmvs_controls(trimmed);
        if !core.is_empty() && core != trimmed {
            if self.is_already_translated(core) {
                return None;
            }
            if let Some(mapped) = self.lookup_with_crlf(core, speaker_first) {
                return Some(format!(
                    "{lead_ws}{lead_ctrl}{mapped}{trail_ctrl}{trail_ws}"
                ));
            }
            if let Some(mapped) = self.lookup_speaker_brackets(core) {
                return Some(format!(
                    "{lead_ws}{lead_ctrl}{mapped}{trail_ctrl}{trail_ws}"
                ));
            }
        }

        // 6. Fallback stripping {base/ruby} -> base
        if let Some(stripped) = strip_cmvs_ruby(trimmed)
            && !self.is_already_translated(&stripped)
            && let Some(mapped) = self.lookup_with_crlf(&stripped, speaker_first)
        {
            return Some(format!("{lead_ws}{mapped}{trail_ws}"));
        }
        if !core.is_empty()
            && core != trimmed
            && let Some(stripped) = strip_cmvs_ruby(core)
            && !self.is_already_translated(&stripped)
            && let Some(mapped) = self.lookup_with_crlf(&stripped, speaker_first)
        {
            return Some(format!(
                "{lead_ws}{lead_ctrl}{mapped}{trail_ctrl}{trail_ws}"
            ));
        }

        None
    }

    fn resolve_multiline(&self, text: &str) -> Option<String> {
        let normalized: Cow<'_, str> = if text.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(text)
        };
        if normalized.contains('\n') {
            let non_empty = normalized
                .split('\n')
                .filter(|line| !line.trim().is_empty())
                .count();
            if non_empty >= 2 {
                let mut changed = false;
                let mut lines = Vec::new();
                for line in normalized.split('\n') {
                    if let Some(mapped) = self.resolve_whole(line, false) {
                        changed = true;
                        lines.push(mapped);
                    } else {
                        lines.push(line.to_owned());
                    }
                }
                if changed {
                    return Some(lines.join("\n"));
                }
            }
        }
        if normalized.contains("\\n") {
            let non_empty = normalized
                .split("\\n")
                .filter(|line| !line.trim().is_empty())
                .count();
            if non_empty >= 2 {
                let mut changed = false;
                let mut lines = Vec::new();
                for line in normalized.split("\\n") {
                    if let Some(mapped) = self.resolve_whole(line, false) {
                        changed = true;
                        lines.push(mapped);
                    } else {
                        lines.push(line.to_owned());
                    }
                }
                if changed {
                    return Some(lines.join("\\n"));
                }
            }
        }
        None
    }
}

impl TextHookProvider for TextHook {
    fn font_priority(&self) -> bool {
        self.font_priority
    }

    fn resolve_text(&self, encoding: TextEncoding, raw: &[u8]) -> Option<String> {
        if !self.active {
            return None;
        }
        let decoded = decode_raw(encoding, raw)?;
        self.resolve_text_str(&decoded)
    }

    fn resolve_speaker(&self, encoding: TextEncoding, raw: &[u8]) -> Option<String> {
        if !self.active {
            return None;
        }
        let decoded = decode_raw(encoding, raw)?;
        self.resolve_speaker_str(&decoded)
    }
}

fn decode_raw(encoding: TextEncoding, raw: &[u8]) -> Option<Cow<'_, str>> {
    let raw = raw.split(|&b| b == 0).next().unwrap_or(&[]);
    if raw.is_empty() {
        return None;
    }
    crate::font::codec(encoding)
        .ok()?
        .decode_without_bom_handling_and_without_replacement(raw)
}

fn sanitize_bmp(text: &str) -> String {
    if text
        .chars()
        .all(|ch| ch != '\0' && u32::from(ch) <= u32::from(u16::MAX))
    {
        return text.to_owned();
    }
    text.chars()
        .filter(|&ch| ch != '\0' && u32::from(ch) <= u32::from(u16::MAX))
        .collect()
}

fn finalize_translation(original: &str, candidate: String) -> Option<String> {
    let sanitized = sanitize_bmp(&candidate);
    if sanitized.is_empty() || sanitized == original {
        return None;
    }
    Some(sanitized)
}

fn record_translated_value(set: &mut HashSet<String>, value: &str) {
    set.insert(value.to_owned());
    if value.contains("\r\n") {
        set.insert(value.replace("\r\n", "\n"));
    }
    let trimmed = value.trim();
    if !trimmed.is_empty() && trimmed != value {
        set.insert(trimmed.to_owned());
    }
    let (_, core, _) = peel_cmvs_controls(trimmed);
    if !core.is_empty() && core != trimmed {
        set.insert(core.to_owned());
    }
}

fn split_outer_whitespace(text: &str) -> (&str, &str, &str) {
    let trimmed_start = text.trim_start();
    let lead_len = text.len() - trimmed_start.len();
    let trimmed = trimmed_start.trim_end();
    let trail_start = lead_len + trimmed.len();
    (&text[..lead_len], trimmed, &text[trail_start..])
}

fn strip_speaker_brackets(text: &str) -> Option<&str> {
    text.strip_prefix(SPEAKER_PREFIX)
        .and_then(|rest| rest.strip_suffix(SPEAKER_SUFFIX))
}

fn leading_control_len(s: &str) -> usize {
    if s.starts_with("\\wc") || s.starts_with("\\ws") {
        3
    } else if s.starts_with("\\c") || s.starts_with("\\t") || s.starts_with("\\n") {
        2
    } else {
        0
    }
}

fn trailing_control_len(s: &str) -> usize {
    if s.ends_with("\\wc") || s.ends_with("\\ws") {
        3
    } else if s.ends_with("\\c") || s.ends_with("\\t") || s.ends_with("\\n") {
        2
    } else {
        0
    }
}

/// Peels leading and trailing CMVS control escapes (`\c`, `\t`, `\wc`, `\ws`, `\n`)
/// and adjacent whitespace while preserving them verbatim.
fn peel_cmvs_controls(text: &str) -> (&str, &str, &str) {
    let mut start = 0usize;
    let mut end = text.len();
    loop {
        let rest = &text[start..end];
        let ctrl = leading_control_len(rest);
        if ctrl > 0 {
            start += ctrl;
            continue;
        }
        if let Some(ch) = rest.chars().next()
            && ch.is_whitespace()
        {
            start += ch.len_utf8();
            continue;
        }
        break;
    }
    loop {
        let rest = &text[start..end];
        let ctrl = trailing_control_len(rest);
        if ctrl > 0 {
            end -= ctrl;
            continue;
        }
        if let Some(ch) = rest.chars().next_back()
            && ch.is_whitespace()
        {
            end -= ch.len_utf8();
            continue;
        }
        break;
    }
    (&text[..start], &text[start..end], &text[end..])
}

/// Strips CMVS `{base/ruby}` annotations down to `base` for fallback lookup.
fn strip_cmvs_ruby(text: &str) -> Option<String> {
    if !text.contains('{') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut stripped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            // Preserve escaped brace or CMVS escape verbatim.
            let step = if bytes.get(i + 1) == Some(&b'w') && i + 2 < bytes.len() {
                3
            } else if i + 1 < bytes.len() {
                2
            } else {
                1
            };
            out.push_str(&text[i..i + step]);
            i += step;
            continue;
        }
        if bytes[i] == b'{' {
            let rest = &text[i + 1..];
            if let Some(close_rel) = rest.find('}') {
                let group = &rest[..close_rel];
                if !group.contains('{')
                    && let Some(slash_rel) = group.find('/')
                {
                    out.push_str(&group[..slash_rel]);
                    i += 1 + close_rel + 1;
                    stripped = true;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().expect("valid UTF-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    stripped.then_some(out)
}

fn read_section(
    bytes: &[u8],
    pos: &mut usize,
    label: &str,
) -> Result<HashMap<String, String>, String> {
    if *pos + 4 > bytes.len() {
        return Err(format!("RTXTTHK1 truncated reading {label} count"));
    }
    let count =
        u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().expect("4-byte count")) as usize;
    *pos += 4;
    if count > MAX_SECTION_ENTRIES {
        return Err(format!(
            "RTXTTHK1 {label} entry count {count} exceeds limit"
        ));
    }
    let remaining_pairs = (bytes.len() - *pos) / 8;
    if count > remaining_pairs {
        return Err(format!("RTXTTHK1 truncated reading {label} entries"));
    }
    let mut map = HashMap::with_capacity(count);
    for index in 0..count {
        let key = read_utf8_string(bytes, pos, label, index)?;
        let value = sanitize_bmp(&read_utf8_string(bytes, pos, label, index)?);
        map.insert(key, value);
    }
    Ok(map)
}

fn read_utf8_string(
    bytes: &[u8],
    pos: &mut usize,
    label: &str,
    index: usize,
) -> Result<String, String> {
    if *pos + 4 > bytes.len() {
        return Err(format!(
            "RTXTTHK1 truncated reading {label}[{index}] length"
        ));
    }
    let len = u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().expect("4-byte len")) as usize;
    *pos += 4;
    if len > MAX_STRING_BYTES {
        return Err(format!(
            "RTXTTHK1 {label}[{index}] exceeds string byte limit"
        ));
    }
    let end = pos
        .checked_add(len)
        .ok_or_else(|| format!("RTXTTHK1 offset overflow in {label}[{index}]"))?;
    if end > bytes.len() {
        return Err(format!("RTXTTHK1 {label}[{index}] extends past payload end"));
    }
    let text = std::str::from_utf8(&bytes[*pos..end])
        .map_err(|err| format!("RTXTTHK1 {label}[{index}] is invalid UTF-8: {err}"))?;
    *pos = end;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_codec;

    #[test]
    fn parses_valid_and_rejects_malformed_rtxtthk1() {
        let payload = TextHook::encode(
            true,
            &[("アリス", "爱丽丝")],
            &[("10", "按ID译文")],
            &[("おはよう", "早上好")],
        );
        let hook = TextHook::parse(&payload).expect("valid RTXTTHK1");
        assert!(hook.is_active());
        assert!(hook.font_priority());
        assert_eq!(hook.resolve_id("10"), Some("按ID译文"));

        // Empty table with font_priority=true is valid, inactive, and preserves flag.
        let empty = TextHook::encode(true, &[], &[], &[]);
        let parsed = TextHook::parse(&empty).expect("valid empty table");
        assert!(!parsed.is_active());
        assert!(parsed.font_priority());

        // Malformed cases: too short, bad magic, bad version, trailing byte, forged count,
        // truncated string, invalid UTF-8.
        assert!(TextHook::parse(b"SHORT").is_err());

        let mut bad_magic = payload.clone();
        bad_magic[0] = b'X';
        assert!(TextHook::parse(&bad_magic).is_err());

        let mut bad_version = payload.clone();
        bad_version[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert!(TextHook::parse(&bad_version).is_err());

        let mut trailing = payload.clone();
        trailing.push(0);
        assert!(TextHook::parse(&trailing).is_err());

        let mut forged = TextHook::encode(false, &[], &[], &[]);
        forged[16..20].copy_from_slice(&2_000_000u32.to_le_bytes());
        assert!(TextHook::parse(&forged).is_err());

        let mut truncated = payload.clone();
        truncated.pop();
        assert!(TextHook::parse(&truncated).is_err());

        let mut bad_utf8 = TextHook::encode(false, &[("a", "b")], &[], &[]);
        let last = bad_utf8.len() - 1;
        bad_utf8[last] = 0xff;
        assert!(TextHook::parse(&bad_utf8).is_err());
    }

    #[test]
    fn resolves_shift_jis_and_gbk_with_controls_ruby_speakers_and_multiline() {
        let payload = TextHook::encode(
            true,
            &[("アリス", "爱丽丝"), ("共有", "角色名")],
            &[],
            &[
                ("共有", "正文译文"),
                ("おはよう。", "早上好。"),
                ("漢字のテスト", "汉字测试"),
                ("一行目\n二行目", "第一行\n第二行"),
                ("二行目のみ", "仅第二行"),
                ("絵文字", "你好😀\0世界"),
            ],
        );
        let hook = TextHook::parse(&payload).expect("valid RTXTTHK1");

        // Precedence: resolve_text prefers by_text; resolve_speaker prefers speakers.
        let shared_sjis = text_codec::encode(TextEncoding::ShiftJis, "共有").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &shared_sjis)
                .as_deref(),
            Some("正文译文")
        );
        assert_eq!(
            hook.resolve_speaker(TextEncoding::ShiftJis, &shared_sjis)
                .as_deref(),
            Some("角色名")
        );

        // Whitespace and U+3000 preservation + 【speaker】 wrapper.
        let speaker_sjis = text_codec::encode(TextEncoding::ShiftJis, "\u{3000}【アリス】 ").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &speaker_sjis)
                .as_deref(),
            Some("\u{3000}【爱丽丝】 ")
        );

        // Leading/trailing CMVS control escapes preserved (\c, \t, \wc, \ws, \n).
        let ctrl_sjis =
            text_codec::encode(TextEncoding::ShiftJis, "\\c\\wc\u{3000}おはよう。\\ws\\n").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &ctrl_sjis)
                .as_deref(),
            Some("\\c\\wc\u{3000}早上好。\\ws\\n")
        );
        let ctrl_speaker =
            text_codec::encode(TextEncoding::ShiftJis, "\\t【アリス】\\n").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &ctrl_speaker)
                .as_deref(),
            Some("\\t【爱丽丝】\\n")
        );

        // Ruby fallback: {base/ruby} -> base.
        let ruby_sjis =
            text_codec::encode(TextEncoding::ShiftJis, "\\c{漢字/かんじ}のテスト\\n").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &ruby_sjis)
                .as_deref(),
            Some("\\c汉字测试\\n")
        );

        // CRLF normalization.
        let crlf_sjis =
            text_codec::encode(TextEncoding::ShiftJis, "一行目\r\n二行目").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &crlf_sjis)
                .as_deref(),
            Some("第一行\n第二行")
        );

        // Multi-line \n split fallback (both LF and literal CMVS \n).
        let multiline_lf =
            text_codec::encode(TextEncoding::ShiftJis, "【アリス】\n二行目のみ").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &multiline_lf)
                .as_deref(),
            Some("【爱丽丝】\n仅第二行")
        );
        let multiline_cmvs =
            text_codec::encode(TextEncoding::ShiftJis, "【アリス】\\n\\cおはよう。").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &multiline_cmvs)
                .as_deref(),
            Some("【爱丽丝】\\n\\c早上好。")
        );

        // Non-BMP and NUL characters are filtered out so CMVS u16 BMP glyphs stay valid.
        let emoji_sjis = text_codec::encode(TextEncoding::ShiftJis, "絵文字").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::ShiftJis, &emoji_sjis)
                .as_deref(),
            Some("你好世界")
        );

        // GBK decoding works through encoding_rs as well.
        let gbk_raw = text_codec::encode(TextEncoding::Gbk, "共有").unwrap();
        assert_eq!(
            hook.resolve_text(TextEncoding::Gbk, &gbk_raw).as_deref(),
            Some("正文译文")
        );
    }

    #[test]
    fn double_translation_guard_prevents_chaining_and_retranslation() {
        let payload = TextHook::encode(
            false,
            &[("アリス", "爱丽丝"), ("爱丽丝", "艾丽丝")],
            &[],
            &[
                ("おはよう", "早上好"),
                ("早上好", "早安"),
                ("同一", "同一"),
            ],
        );
        let hook = TextHook::parse(&payload).expect("valid RTXTTHK1");

        // First translation succeeds.
        let first = hook
            .resolve_text(TextEncoding::Utf8, "おはよう".as_bytes())
            .expect("translates once");
        assert_eq!(first, "早上好");
        // Feeding the translated output back must NOT re-translate to "早安".
        assert_eq!(
            hook.resolve_text(TextEncoding::Utf8, first.as_bytes()),
            None
        );
        // Same for control-wrapped and speaker-wrapped forms.
        assert_eq!(
            hook.resolve_text(TextEncoding::Utf8, "\\c早上好\\n".as_bytes()),
            None
        );
        assert_eq!(
            hook.resolve_text(TextEncoding::Utf8, "【爱丽丝】".as_bytes()),
            None
        );
        assert_eq!(
            hook.resolve_speaker(TextEncoding::Utf8, "爱丽丝".as_bytes()),
            None
        );
        // Identity mapping returns None so legacy encoding is preserved.
        assert_eq!(
            hook.resolve_text(TextEncoding::Utf8, "同一".as_bytes()),
            None
        );
    }
}
