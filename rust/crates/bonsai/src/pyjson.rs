//! A Python-exact ``json.dumps`` for CLI output (indent 2, sorted keys,
//! ``ensure_ascii`` escaping, Python float ``repr``). This is *not* the
//! compact chaining canonicalization — it is the human/machine-facing renderer.

use bonsai_substrate::identity::py_repr_float;
use serde_json::Value;

/// ``json.dumps(value, indent=2, sort_keys=True)`` — the default the read
/// commands use (``ensure_ascii`` defaults True, so non-ASCII is escaped).
pub fn dumps(value: &Value) -> String {
    dumps_opts(value, Some(2), true, true)
}

/// ``json.dumps(value, ensure_ascii=False)`` — compact, insertion order.
pub fn dumps_compact_utf8(value: &Value) -> String {
    dumps_opts(value, None, false, false)
}

pub fn dumps_opts(
    value: &Value,
    indent: Option<usize>,
    sort_keys: bool,
    ensure_ascii: bool,
) -> String {
    let mut out = String::new();
    write_value(&mut out, value, indent, sort_keys, ensure_ascii, 0);
    out
}

fn newline_indent(out: &mut String, indent: Option<usize>, level: usize) {
    if let Some(width) = indent {
        out.push('\n');
        for _ in 0..level * width {
            out.push(' ');
        }
    }
}

fn write_value(
    out: &mut String,
    value: &Value,
    indent: Option<usize>,
    sort_keys: bool,
    ensure_ascii: bool,
    level: usize,
) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains('.') || text.contains('e') || text.contains('E') {
                out.push_str(&py_repr_float(n.as_f64().unwrap_or(0.0)));
            } else if text == "-0" {
                out.push('0');
            } else {
                out.push_str(&text);
            }
        }
        Value::String(s) => write_string(out, s, ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline_indent(out, indent, level + 1);
                write_value(out, item, indent, sort_keys, ensure_ascii, level + 1);
            }
            newline_indent(out, indent, level);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            out.push('{');
            for (i, (key, val)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline_indent(out, indent, level + 1);
                write_string(out, key, ensure_ascii);
                out.push_str(": ");
                write_value(out, val, indent, sort_keys, ensure_ascii, level + 1);
            }
            newline_indent(out, indent, level);
            out.push('}');
        }
    }
}

fn write_string(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if ensure_ascii && (c as u32) >= 0x80 => {
                write_ascii_escape(out, c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_ascii_escape(out: &mut String, cp: u32) {
    if cp <= 0xFFFF {
        out.push_str(&format!("\\u{cp:04x}"));
    } else {
        let c = cp - 0x10000;
        let high = 0xD800 + (c >> 10);
        let low = 0xDC00 + (c & 0x3FF);
        out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
    }
}
