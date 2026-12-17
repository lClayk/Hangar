//! Data files (`.json`, `.toml`, `.yaml`, and Argon's `.msgpack`) become ModuleScripts returning a
//! Lua table literal, written exactly as Rojo writes it, so a place built by Hangar matches one
//! built by Rojo.

use yaml_rust2::Yaml;

/// A data file's value. Map keys keep the order they should be written in; MessagePack and YAML
/// have keys that are not strings.
pub(crate) enum Data {
    Nil,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Data>),
    Map(Vec<(Data, Data)>),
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

/// YAML mappings keep the file's order, and their keys their type: `1:` is `[1]`, not `["1"]`.
/// `.inf`, `-.inf` and `.nan` are those numbers.
pub(crate) fn from_yaml(value: &Yaml) -> Data {
    match value {
        Yaml::Real(_) => Data::Number(value.as_f64().unwrap_or_default()),
        Yaml::Integer(i) => Data::Number(*i as f64),
        Yaml::String(s) => Data::String(s.clone()),
        Yaml::Boolean(b) => Data::Bool(*b),
        Yaml::Array(a) => Data::Array(a.iter().map(from_yaml).collect()),
        Yaml::Hash(h) => Data::Map(
            h.iter()
                .map(|(k, v)| {
                    // A table key cannot be nil, nor a table here.
                    let key = match k {
                        Yaml::String(_) | Yaml::Real(_) | Yaml::Integer(_) | Yaml::Boolean(_) => from_yaml(k),
                        _ => Data::String(String::new()),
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
    Data::Map(entries.into_iter().map(|(key, value)| (Data::String(key), value)).collect())
}

/// MessagePack keeps the file's order and its keys as they are, as Argon reads it. Binary reads as
/// a string, and extension types as nil.
pub(crate) fn from_msgpack(value: &rmpv::Value) -> Data {
    use rmpv::Value;
    match value {
        Value::Nil | Value::Ext(..) => Data::Nil,
        Value::Boolean(b) => Data::Bool(*b),
        Value::Integer(i) => Data::Number(i.as_f64().unwrap_or_default()),
        Value::F32(f) => Data::Number(f64::from(*f)),
        Value::F64(f) => Data::Number(*f),
        Value::String(s) => Data::String(String::from_utf8_lossy(s.as_bytes()).into_owned()),
        Value::Binary(b) => Data::String(String::from_utf8_lossy(b).into_owned()),
        Value::Array(a) => Data::Array(a.iter().map(from_msgpack).collect()),
        Value::Map(m) => Data::Map(m.iter().map(|(k, v)| (from_msgpack(k), from_msgpack(v))).collect()),
    }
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
        Data::Number(n) if n.is_nan() => out.push_str("0/0"),
        Data::Number(n) if n.is_infinite() => out.push_str(if *n > 0.0 { "math.huge" } else { "-math.huge" }),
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
                match key {
                    Data::String(key) if is_identifier(key) => out.push_str(key),
                    key => {
                        out.push('[');
                        write(out, key, depth + 1);
                        out.push(']');
                    }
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
    fn msgpack_keeps_its_keys_and_order() {
        use rmpv::Value;
        let value = Value::Map(vec![
            (Value::from("z"), Value::from(f64::INFINITY)),
            (Value::from(1), Value::Array(vec![Value::from(true), Value::Nil])),
            (Value::from("a b"), Value::from(f64::NAN)),
        ]);
        assert_eq!(
            module_source(&from_msgpack(&value)),
            "return {\n\tz = math.huge,\n\t[1] = {true, nil},\n\t[\"a b\"] = 0/0,\n}"
        );
    }

    #[test]
    fn yaml_keeps_its_order() {
        let docs = yaml_rust2::YamlLoader::load_from_str("z: 1.0\na: ~\n").unwrap();
        assert_eq!(module_source(&from_yaml(&docs[0])), "return {\n\tz = 1,\n\ta = nil,\n}");
    }

    #[test]
    fn yaml_keys_keep_their_type_and_special_reals_read_as_numbers() {
        let text = "1: one\n\"2\": two\n1.5: half\ntrue: false\nhigh: .inf\nlow: -.inf\nodd: .nan\n";
        let docs = yaml_rust2::YamlLoader::load_from_str(text).unwrap();
        assert_eq!(
            module_source(&from_yaml(&docs[0])),
            "return {\n\t[1] = \"one\",\n\t[\"2\"] = \"two\",\n\t[1.5] = \"half\",\n\t[true] = false,\n\
             \thigh = math.huge,\n\tlow = -math.huge,\n\todd = 0/0,\n}"
        );
    }
}
