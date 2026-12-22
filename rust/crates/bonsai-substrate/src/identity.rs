//! Content-identity primitives: hashing, canonical serialization, spans, claim
//! ids.
//!
//! Everything in bonsai hashes through these functions. Identity is
//! ``sha256(bytes)`` — never a path (C1). ``canonical_json`` is the chaining
//! serialization: the same logical value must produce the same bytes everywhere,
//! so ``sha256_hex`` over it is a stable identity.
//!
//! The canonical form matches the Python reference byte-for-byte: every string
//! is NFC-normalized, object keys are sorted, separators are compact, non-ASCII
//! is emitted as UTF-8, and floats use CPython's ``repr`` formatting (shortest
//! round-trip, fixed notation for ``1e-4 <= |x| < 1e16``, scientific otherwise
//! with a sign and a two-digit exponent). The conformance goldens pin this; a
//! divergence silently changes every digest.

use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

/// Whether ``value`` is a 64-character lowercase hex sha256 digest.
pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Bare sha256 digest of ``data`` as a lowercase hex string. Never a path.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A JSON-native copy with every string normalized to Unicode **NFC**.
///
/// NFC and NFD are two byte spellings of the same text, so a canonical form
/// that did not normalize would hash them to different identities. Dict keys
/// are normalized as well as values; non-string leaves are returned unchanged.
pub fn normalize_json(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(s.nfc().collect()),
        Value::Array(items) => Value::Array(items.iter().map(normalize_json).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, val) in map {
                out.insert(key.nfc().collect(), normalize_json(val));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// The canonical serialization error: a non-finite float (NaN/Infinity), which
/// has no JSON form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanonicalError;

impl std::fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("non-finite float is not valid JSON")
    }
}

/// Deterministic, order-independent, compact, UTF-8 JSON bytes (Python parity).
pub fn canonical_json(value: &Value) -> Result<Vec<u8>, CanonicalError> {
    let mut buf = Vec::new();
    write_json(&mut buf, &normalize_json(value))?;
    Ok(buf)
}

/// Whether a number has a canonical JSON serialization.
///
/// Integer literals are always canonical (including arbitrary-precision ones
/// that `as_f64` cannot represent). A float literal is canonical only when it
/// maps to a finite `f64`; overflow literals like `1e999` parse into
/// `Value::Number` under `arbitrary_precision` but cannot be serialized.
pub fn is_canonical_number(n: &serde_json::Number) -> bool {
    let text = n.to_string();
    let is_float = text.contains('.') || text.contains('e') || text.contains('E');
    !is_float || n.as_f64().is_some_and(f64::is_finite)
}

fn write_json(buf: &mut Vec<u8>, value: &Value) -> Result<(), CanonicalError> {
    match value {
        Value::Null => buf.extend_from_slice(b"null"),
        Value::Bool(true) => buf.extend_from_slice(b"true"),
        Value::Bool(false) => buf.extend_from_slice(b"false"),
        Value::Number(n) => {
            let text = n.to_string();
            let is_float = text.contains('.') || text.contains('e') || text.contains('E');
            if is_float {
                let f = n.as_f64().ok_or(CanonicalError)?;
                if !f.is_finite() {
                    return Err(CanonicalError);
                }
                buf.extend_from_slice(py_repr_float(f).as_bytes());
            } else if text == "-0" {
                // Python's json.loads("-0") yields int 0; the canonical form is "0".
                buf.extend_from_slice(b"0");
            } else {
                // An integer, emitted exactly (arbitrary precision survives).
                buf.extend_from_slice(text.as_bytes());
            }
        }
        Value::String(s) => write_json_string(buf, s),
        Value::Array(items) => {
            buf.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    buf.push(b',');
                }
                write_json(buf, item)?;
            }
            buf.push(b']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            buf.push(b'{');
            for (i, (key, val)) in entries.iter().enumerate() {
                if i > 0 {
                    buf.push(b',');
                }
                write_json_string(buf, key);
                buf.push(b':');
                write_json(buf, val)?;
            }
            buf.push(b'}');
        }
    }
    Ok(())
}

fn write_json_string(buf: &mut Vec<u8>, s: &str) {
    buf.push(b'"');
    for c in s.chars() {
        match c {
            '"' => buf.extend_from_slice(b"\\\""),
            '\\' => buf.extend_from_slice(b"\\\\"),
            '\u{08}' => buf.extend_from_slice(b"\\b"),
            '\u{0c}' => buf.extend_from_slice(b"\\f"),
            '\n' => buf.extend_from_slice(b"\\n"),
            '\r' => buf.extend_from_slice(b"\\r"),
            '\t' => buf.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                use std::io::Write as _;
                let _ = write!(buf, "\\u{:04x}", c as u32);
            }
            c => {
                let mut tmp = [0u8; 4];
                buf.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
            }
        }
    }
    buf.push(b'"');
}

/// CPython's ``repr`` of a finite float: shortest round-trip digits, fixed
/// notation for ``1e-4 <= |x| < 1e16``, scientific otherwise.
pub fn py_repr_float(x: f64) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    let negative = x.is_sign_negative();
    let s = format!("{:e}", x); // shortest round-trip, e.g. "1.23e5", "-9.999e-5"
    let (mantissa, exp) = s.split_once('e').expect("format !{:e} has no exponent");
    let mantissa = mantissa.trim_start_matches('-');
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let e: i32 = exp.parse().expect("exponent is an integer");

    let body = if (-4..=15).contains(&e) {
        // Fixed notation.
        if e >= 0 {
            let point = (e + 1) as usize;
            if point >= digits.len() {
                let mut fixed = digits.clone();
                fixed.push_str(&"0".repeat(point - digits.len()));
                fixed.push_str(".0");
                fixed
            } else {
                let (whole, frac) = digits.split_at(point);
                format!("{whole}.{frac}")
            }
        } else {
            format!("0.{}{}", "0".repeat((-e - 1) as usize), digits)
        }
    } else {
        // Scientific: one leading digit, then the rest, then e+NN.
        let (head, tail) = digits.split_at(1);
        let mantissa = if tail.is_empty() {
            head.to_string()
        } else {
            format!("{head}.{tail}")
        };
        let sign = if e < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", e.abs())
    };

    if negative {
        format!("-{body}")
    } else {
        body
    }
}

/// A pointer to a byte range of a content-addressed blob:
/// ``{hash, offset, length}`` for local content, or those three keys plus
/// ``trunk`` for a pointer into another Trunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub hash: String,
    pub offset: usize,
    pub length: usize,
    pub trunk: Option<String>,
}

impl Span {
    pub fn new(hash: String, offset: usize, length: usize) -> Result<Span, &'static str> {
        if !is_digest(&hash) {
            return Err("hash must be a 64-hex sha256 digest");
        }
        Ok(Span {
            hash,
            offset,
            length,
            trunk: None,
        })
    }

    /// A pointer into another Trunk. ``trunk`` must pass
    /// [`crate::trunk::valid_name`].
    pub fn foreign(
        hash: String,
        offset: usize,
        length: usize,
        trunk: String,
    ) -> Result<Span, &'static str> {
        if !crate::trunk::valid_name(&trunk) {
            return Err("trunk must be a valid Trunk name");
        }
        let mut span = Span::new(hash, offset, length)?;
        span.trunk = Some(trunk);
        Ok(span)
    }

    /// Whether this pointer addresses content in the local Trunk (no `trunk`
    /// qualifier). Local lookups must guard on this so a foreign pointer whose
    /// digest collides with local content never matches the local CAS/fold.
    pub fn is_local(&self) -> bool {
        self.trunk.is_none()
    }

    pub fn to_pointer(&self) -> Value {
        let mut pointer = serde_json::Map::new();
        pointer.insert("hash".to_string(), Value::String(self.hash.clone()));
        pointer.insert("offset".to_string(), Value::Number(self.offset.into()));
        pointer.insert("length".to_string(), Value::Number(self.length.into()));
        if let Some(trunk) = &self.trunk {
            pointer.insert("trunk".to_string(), Value::String(trunk.clone()));
        }
        Value::Object(pointer)
    }

    pub fn from_pointer(pointer: &Value) -> Option<Span> {
        let map = pointer.as_object()?;
        let has_trunk = map.contains_key("trunk");
        let expected_keys = if has_trunk { 4 } else { 3 };
        if map.len() != expected_keys
            || !map.contains_key("hash")
            || !map.contains_key("offset")
            || !map.contains_key("length")
        {
            return None;
        }
        let hash = map.get("hash")?.as_str()?.to_string();
        let offset = map.get("offset")?.as_u64()? as usize;
        let length = map.get("length")?.as_u64()? as usize;
        if has_trunk {
            let trunk = map.get("trunk")?.as_str()?.to_string();
            Span::foreign(hash, offset, length, trunk).ok()
        } else {
            Span::new(hash, offset, length).ok()
        }
    }
}

/// CPython's ``repr`` of a string: single-quoted (or double-quoted when the
/// string contains a single quote but no double quote), with ``\x``/``\u``
/// escapes for non-printable characters.
pub fn py_repr_str(s: impl AsRef<str>) -> String {
    let s = s.as_ref();
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if !is_py_printable(c) => {
                let cp = c as u32;
                if cp < 0x100 {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else if cp < 0x10000 {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// A reasonable approximation of Python's ``str.isprintable()``: false for
/// control, format, separator (except space), private-use, and non-character
/// code points.
fn is_py_printable(c: char) -> bool {
    let cp = c as u32;
    if cp < 0x20 || (0x7f..=0x9f).contains(&cp) || (0xd800..=0xdfff).contains(&cp) {
        return false;
    }
    let separator_or_space = cp == 0x2028
        || cp == 0x2029
        || cp == 0x00a0
        || cp == 0x1680
        || (0x2000..=0x200a).contains(&cp)
        || cp == 0x202f
        || cp == 0x205f
        || cp == 0x3000;
    let format = cp == 0x00ad
        || (0x0600..=0x0605).contains(&cp)
        || cp == 0x061c
        || cp == 0x06dd
        || cp == 0x070f
        || cp == 0x08e2
        || cp == 0x180e
        || (0x200b..=0x200f).contains(&cp)
        || (0x202a..=0x202e).contains(&cp)
        || (0x2060..=0x2064).contains(&cp)
        || (0x2066..=0x206f).contains(&cp)
        || cp == 0xfeff
        || (0xfff9..=0xfffb).contains(&cp);
    let private_use = (0xe000..=0xf8ff).contains(&cp)
        || (0xf0000..=0xffffd).contains(&cp)
        || (0x100000..=0x10fffd).contains(&cp);
    let nonchar = (0xfdd0..=0xfdef).contains(&cp) || cp == 0xfffe || cp == 0xffff;
    !(separator_or_space || format || private_use || nonchar)
}

/// CPython's ``repr`` of a JSON-native value (dicts and lists in insertion
/// order, single-quoted strings, ``None``/``True``/``False``).
///
/// The gate embeds a pointer dict in two detail strings (``cite span out of
/// range: {pointer}``), which is why insertion order must survive parsing —
/// ``serde_json``'s ``preserve_order`` feature.
pub fn py_repr_value(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => {
            let text = n.to_string();
            let is_float = text.contains('.') || text.contains('e') || text.contains('E');
            if is_float {
                match n.as_f64() {
                    Some(f) if f.is_finite() => py_repr_float(f),
                    // Overflow literals (e.g. `1e999`) have no finite float;
                    // keep their literal text instead of panicking.
                    _ => text,
                }
            } else {
                text
            }
        }
        Value::String(s) => py_repr_str(s),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(py_repr_value).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, val)| format!("{}: {}", py_repr_str(k), py_repr_value(val)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Content-derived id of a fact's claim key: ``sha256_hex(canonical_json(key))``.
///
/// It hashes the *key*, not the value, so the id is stable across value changes.
/// ``canonical_json`` NFC-normalizes, so the id is spelling-independent.
pub fn claim_id(key: &str) -> String {
    let bytes = canonical_json(&Value::String(key.to_string()))
        .expect("a string is always canonicalizable");
    sha256_hex(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_shape() {
        let zeros = "0".repeat(64);
        let f = "f".repeat(64);
        assert!(is_digest(&zeros));
        assert!(is_digest(&f));
        assert!(!is_digest("0".repeat(63).as_str()));
        assert!(!is_digest("0".repeat(65).as_str()));
        assert!(!is_digest("F".repeat(64).as_str())); // uppercase is not a digest
        assert!(!is_digest("g".repeat(64).as_str()));
    }

    #[test]
    fn sha256_known() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn canonical_matches_python() {
        // Sorted keys, compact separators, NFC, UTF-8 (not escaped).
        let v = serde_json::json!({"b": 1, "a": "caf\u{e9}"});
        assert_eq!(
            String::from_utf8(canonical_json(&v).unwrap()).unwrap(),
            "{\"a\":\"café\",\"b\":1}"
        );
        // NFD input normalizes to NFC.
        let nfd = serde_json::json!({"a": "cafe\u{301}"});
        assert_eq!(
            String::from_utf8(canonical_json(&nfd).unwrap()).unwrap(),
            "{\"a\":\"café\"}"
        );
    }

    #[test]
    fn canonical_escapes_match_python() {
        let v = serde_json::json!({"s": "a\"b\\c\nd\te"});
        assert_eq!(
            String::from_utf8(canonical_json(&v).unwrap()).unwrap(),
            "{\"s\":\"a\\\"b\\\\c\\nd\\te\"}"
        );
        // Control char 0x01 -> \u0001.
        let ctl = serde_json::json!({"s": "\u{01}"});
        assert_eq!(
            String::from_utf8(canonical_json(&ctl).unwrap()).unwrap(),
            "{\"s\":\"\\u0001\"}"
        );
        // A control char whose hex has a letter (0x0b) pins the digit case:
        // Python emits `\u000b`, never `\u000B`.
        let ctl = serde_json::json!({"s": "\u{0b}"});
        assert_eq!(
            String::from_utf8(canonical_json(&ctl).unwrap()).unwrap(),
            "{\"s\":\"\\u000b\"}"
        );
    }

    #[test]
    fn canonical_int_vs_float() {
        assert_eq!(
            String::from_utf8(canonical_json(&serde_json::json!({"v": 1})).unwrap()).unwrap(),
            "{\"v\":1}"
        );
        assert_eq!(
            String::from_utf8(canonical_json(&serde_json::json!({"v": 1.0})).unwrap()).unwrap(),
            "{\"v\":1.0}"
        );
    }

    #[test]
    // The 3.141592653589793 row is a deliberate literal that pins CPython's
    // repr of that exact f64 value, not an approximation of PI.
    #[allow(clippy::approx_constant)]
    fn float_repr_matches_python() {
        let cases: &[(f64, &str)] = &[
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (-1.0, "-1.0"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (1e-4, "0.0001"),
            (9.999e-5, "9.999e-05"),
            (1e-5, "1e-05"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (9999999999999998.0, "9999999999999998.0"),
            (1e23, "1e+23"),
            (1.23e23, "1.23e+23"),
            (123456.789, "123456.789"),
            (1e-7, "1e-07"),
            (3.141592653589793, "3.141592653589793"),
            (2.2250738585072014e-308, "2.2250738585072014e-308"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (0.30000000000000004, "0.30000000000000004"),
            (5.0, "5.0"),
            (0.001, "0.001"),
            (123.0, "123.0"),
            (0.5, "0.5"),
            (-2.5, "-2.5"),
            (100.0, "100.0"),
            (12345.678, "12345.678"),
            (1e20, "1e+20"),
        ];
        for (x, want) in cases {
            assert_eq!(&py_repr_float(*x), want, "float {x:?}");
        }
    }

    #[test]
    fn claim_id_is_stable_and_normalized() {
        // NFD and NFC spellings of the same text produce the same id.
        assert_eq!(claim_id("caf\u{e9}"), claim_id("cafe\u{301}"));
    }

    #[test]
    fn canonical_is_order_independent() {
        let a = serde_json::json!({"a": 1, "b": [1, 2], "c": {"x": "y"}});
        // Same object, keys in a different insertion order.
        let b: Value = serde_json::from_str(r#"{"c":{"x":"y"},"b":[1,2],"a":1}"#).unwrap();
        assert_eq!(canonical_json(&a).unwrap(), canonical_json(&b).unwrap());
    }

    #[test]
    fn canonical_is_idempotent() {
        let v =
            serde_json::json!({"nested": {"b": 2, "a": 1}, "list": [3, 1, 2], "s": "Stra\u{df}e"});
        let once = canonical_json(&v).unwrap();
        let parsed: Value = serde_json::from_slice(&once).unwrap();
        assert_eq!(canonical_json(&parsed).unwrap(), once);
    }
}
