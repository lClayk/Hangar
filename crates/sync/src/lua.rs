//! Data files (`.json`, `.toml`, `.yaml`) become ModuleScripts returning a Lua table literal, written
//! exactly as Rojo writes it, so a place built by Hangar matches one built by Rojo.

use yaml_rust2::Yaml;

/// A data file's value. Map keys keep the order they should be written in.
pub(crate) enum Data {
    Nil,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Data>),
    Map(Vec<(String, Data)>),
}

/// JSON objects are written with sorted keys, as Rojo does.
pub(crate) fn from_json(value: &serde_json::Value) -> Data {
    use serde_json::Value;
    match value {
        Value::Null => Data::Nil,
        Value::Bool(b) => Data::Bool(*b),
        Value::Number(n) => Data::Number(n.as_f64().unwrap_or_default()),
        Value::String(s) => Data::String(s.clone()),
        Value::Array(a) => Data::Array(a.iter().map(from_json).collect()),
        Value::Object(o) => sorted(o.iter().map(|(k, v)| (k.clone(), from_json(v))).collect()),
    }
}

/// TOML tables are written with sorted keys; dates become strings.
pub(crate) fn from_toml(value: &toml::Value) -> Data {
    use toml::Value;
    match value {
        Value::String(s) => Data::String(s.clone()),
        Value::Integer(i) => Data::Number(*i as f64),
        Value::Float(f) => Data::Number(*f),
        Value::Boolean(b) => Data::Bool(*b),
        Value::Datetime(d) => Data::String(d.to_string()),
        Value::Array(a) => Data::Array(a.iter().map(from_toml).collect()),
        Value::Table(t) => sorted(t.iter().map(|(k, v)| (k.clone(), from_toml(v))).collect()),
    }
}

/// YAML mappings keep the file's order.
pub(crate) fn from_yaml(value: &Yaml) -> Data {
    match value {
        Yaml::Real(r) => Data::Number(r.parse().unwrap_or_default()),
        Yaml::Integer(i) => Data::Number(*i as f64),
        Yaml::String(s) => Data::String(s.clone()),
        Yaml::Boolean(b) => Data::Bool(*b),
        Yaml::Array(a) => Data::Array(a.iter().map(from_yaml).collect()),
        Yaml::Hash(h) => Data::Map(
            h.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Yaml::String(s) | Yaml::Real(s) => s.clone(),
                        Yaml::Integer(i) => i.to_string(),
                        Yaml::Boolean(b) => b.to_string(),
                        _ => String::new(),
                    };
                    (key, from_yaml(v))
                })
                .collect(),
        ),
        _ => Data::Nil,
    }
}

fn sorted(mut entries: Vec<(String, Data)>) -> Data {
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Data::Map(entries)
}

/// `return <literal>` for a data file's value.
pub(crate) fn module_source(data: &Data) -> String {
    let mut out = String::from("return ");
    write(&mut out, data, 0);
    out
}

const KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "until", "while",
];

fn is_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&key)
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Maps open a line per entry, one level deeper; arrays stay on one line at the same level.
fn write(out: &mut String, data: &Data, depth: usize) {
    match data {
        Data::Nil => out.push_str("nil"),
        Data::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Data::Number(n) => out.push_str(&n.to_string()),
        Data::String(s) => write_string(out, s),
        Data::Array(items) => {
            out.push('{');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(out, item, depth);
            }
            out.push('}');
        }
        Data::Map(entries) => {
            out.push_str("{\n");
            for (key, value) in entries {
                out.push_str(&"\t".repeat(depth + 1));
                if is_identifier(key) {
                    out.push_str(key);
                } else {
                    out.push('[');
                    write_string(out, key);
                    out.push(']');
                }
                out.push_str(" = ");
                write(out, value, depth + 1);
                out.push_str(",\n");
            }
            out.push_str(&"\t".repeat(depth));
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_is_written_like_rojo() {
        let data = json!({ "b": [1, { "c": null }], "a": 1.5, "end": "x\"\n", "e": {}, "f": [] });
        assert_eq!(
            module_source(&from_json(&data)),
            "return {\n\ta = 1.5,\n\tb = {1, {\n\t\tc = nil,\n\t}},\n\te = {\n\t},\n\t[\"end\"] = \"x\\\"\\n\",\n\tf = {},\n}"
        );
    }

    #[test]
    fn yaml_keeps_its_order() {
        let docs = yaml_rust2::YamlLoader::load_from_str("z: 1.0\na: ~\n").unwrap();
        assert_eq!(module_source(&from_yaml(&docs[0])), "return {\n\tz = 1,\n\ta = nil,\n}");
    }
}
