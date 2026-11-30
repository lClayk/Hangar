//! Turns property and attribute values written in project, meta and JSON model files into typed
//! values, the way Rojo reads them: either fully qualified (`{"Vector3": [1, 2, 3]}`) or implicit
//! (`[1, 2, 3]`), where the property's type comes from the reflection database.

use rbx_dom_weak::types::{
    Attributes, BinaryString, CFrame, Color3, Color3uint8, Content, ContentId, Enum, Font, FontStyle, FontWeight,
    MaterialColors, Matrix3, NumberRange, Rect, Tags, UDim, UDim2, Variant, VariantType, Vector2, Vector2int16,
    Vector3, Vector3int16,
};
use rbx_reflection::DataType;
use serde_json::Value;

pub(crate) fn database() -> &'static rbx_reflection::ReflectionDatabase<'static> {
    rbx_reflection_database::get().unwrap_or_else(|_| rbx_reflection_database::get_bundled())
}

/// Whether `class` is a Roblox service, so a project node named after it needs no `$className`.
pub(crate) fn is_service(class: &str) -> bool {
    database().classes.get(class).is_some_and(|c| c.tags.contains(&rbx_reflection::ClassTag::Service))
}

/// The type of `class.property`, looked up through its superclasses.
pub(crate) fn property_type(class: &str, property: &str) -> Option<DataType<'static>> {
    let db = database();
    let mut current = db.classes.get(class);
    while let Some(descriptor) = current {
        if let Some(prop) = descriptor.properties.get(property) {
            return Some(prop.data_type.clone());
        }
        current = descriptor.superclass.and_then(|s| db.classes.get(s));
    }
    None
}

/// A value written as `{"Type": value}`.
fn qualified(value: &Value) -> Option<Variant> {
    match value {
        Value::Object(map) if map.len() == 1 => serde_json::from_value(value.clone()).ok(),
        _ => None,
    }
}

/// Resolves `value` for `class.property`.
pub(crate) fn property(class: &str, property: &str, value: &Value) -> Result<Variant, String> {
    if let Some(variant) = qualified(value) {
        return Ok(variant);
    }
    let ty = property_type(class, property)
        .ok_or_else(|| format!("unknown property {class}.{property}; write its value with an explicit type"))?;
    implicit(&ty, value).ok_or_else(|| {
        let expected = match ty {
            DataType::Enum(name) => format!("an Enum.{name} name or number"),
            DataType::Value(t) => format!("{t:?}"),
            _ => "a supported value".to_string(),
        };
        format!("{class}.{property} expects {expected}, got {value}")
    })
}

/// Resolves an attribute value: bools, numbers and strings implicitly, anything else fully qualified.
pub(crate) fn attribute(value: &Value) -> Result<Variant, String> {
    if let Some(variant) = qualified(value) {
        return Ok(variant);
    }
    match value {
        Value::Bool(b) => Ok(Variant::Bool(*b)),
        Value::Number(n) => Ok(Variant::Float64(n.as_f64().unwrap_or_default())),
        Value::String(s) => Ok(Variant::String(s.clone())),
        _ => Err(format!("attribute value {value} needs an explicit type, like {{\"Vector3\": [1, 2, 3]}}")),
    }
}

/// Resolves a map of attributes, collecting the ones that fail.
pub(crate) fn attributes<'a>(
    into: &mut Attributes,
    values: impl IntoIterator<Item = (&'a String, &'a Value)>,
    errors: &mut Vec<String>,
) {
    for (key, value) in values {
        match attribute(value) {
            Ok(variant) => {
                into.insert(key.clone(), variant);
            }
            Err(e) => errors.push(format!("attribute {key}: {e}")),
        }
    }
}

fn numbers<const N: usize>(value: &Value) -> Option<[f64; N]> {
    let array = value.as_array().filter(|a| a.len() == N)?;
    let mut out = [0.0; N];
    for (slot, v) in out.iter_mut().zip(array) {
        *slot = v.as_f64()?;
    }
    Some(out)
}

fn udim(value: &Value) -> Option<UDim> {
    numbers::<2>(value).map(|[s, o]| UDim::new(s as f32, o as i32))
}

fn implicit(ty: &DataType, value: &Value) -> Option<Variant> {
    let ty = match ty {
        DataType::Enum(name) => {
            let item = match value {
                Value::String(s) => *database().enums.get(name)?.items.get(s.as_str())?,
                Value::Number(n) => u32::try_from(n.as_u64()?).ok()?,
                _ => return None,
            };
            return Some(Variant::Enum(Enum::from_u32(item)));
        }
        DataType::Value(t) => *t,
        _ => return None,
    };
    let number = value.as_f64();
    Some(match ty {
        VariantType::Bool => Variant::Bool(value.as_bool()?),
        VariantType::String => Variant::String(value.as_str()?.to_string()),
        VariantType::BinaryString => Variant::BinaryString(BinaryString::from(value.as_str()?.as_bytes().to_vec())),
        VariantType::ContentId => Variant::ContentId(ContentId::from(value.as_str()?)),
        VariantType::Content => Variant::Content(Content::from(value.as_str()?)),
        VariantType::Float32 => Variant::Float32(number? as f32),
        VariantType::Float64 => Variant::Float64(number?),
        VariantType::Int32 => Variant::Int32(number? as i32),
        VariantType::Int64 => Variant::Int64(number? as i64),
        VariantType::Tags => {
            let tags = value.as_array()?.iter().map(|t| t.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?;
            Variant::Tags(Tags::from(tags))
        }
        VariantType::Vector2 => numbers::<2>(value).map(|[x, y]| Vector2::new(x as f32, y as f32))?.into(),
        VariantType::Vector2int16 => numbers::<2>(value).map(|[x, y]| Vector2int16::new(x as i16, y as i16))?.into(),
        VariantType::Vector3 => numbers::<3>(value).map(|[x, y, z]| Vector3::new(x as f32, y as f32, z as f32))?.into(),
        VariantType::Vector3int16 => {
            numbers::<3>(value).map(|[x, y, z]| Vector3int16::new(x as i16, y as i16, z as i16))?.into()
        }
        VariantType::Color3 => numbers::<3>(value).map(|[r, g, b]| Color3::new(r as f32, g as f32, b as f32))?.into(),
        VariantType::Color3uint8 => {
            numbers::<3>(value).map(|[r, g, b]| Color3uint8::new(r as u8, g as u8, b as u8))?.into()
        }
        VariantType::UDim => udim(value)?.into(),
        VariantType::UDim2 => {
            let parts = value.as_array().filter(|a| a.len() == 2)?;
            UDim2::new(udim(&parts[0])?, udim(&parts[1])?).into()
        }
        VariantType::NumberRange => numbers::<2>(value).map(|[a, b]| NumberRange::new(a as f32, b as f32))?.into(),
        VariantType::Rect => numbers::<4>(value)
            .map(|[a, b, c, d]| Rect::new(Vector2::new(a as f32, b as f32), Vector2::new(c as f32, d as f32)))?
            .into(),
        VariantType::CFrame => cframe(value)?.into(),
        VariantType::OptionalCFrame => Variant::OptionalCFrame(Some(cframe(value)?)),
        VariantType::Font => {
            let map = value.as_object()?;
            let family = map.get("family")?.as_str()?;
            let weight: FontWeight = match map.get("weight") {
                Some(w) => serde_json::from_value(w.clone()).ok()?,
                None => FontWeight::Regular,
            };
            let style: FontStyle = match map.get("style") {
                Some(s) => serde_json::from_value(s.clone()).ok()?,
                None => FontStyle::Normal,
            };
            let mut font = Font::new(family, weight, style);
            font.cached_face_id = map.get("cachedFaceId").and_then(Value::as_str).map(str::to_string);
            font.into()
        }
        // Rojo's form: {"Grass": [10, 20, 30], ...}.
        VariantType::MaterialColors => {
            Variant::MaterialColors(serde_json::from_value::<MaterialColors>(value.clone()).ok()?)
        }
        VariantType::Attributes => {
            let mut attrs = Attributes::new();
            for (key, v) in value.as_object()? {
                attrs.insert(key.clone(), attribute(v).ok()?);
            }
            attrs.into()
        }
        _ => return None,
    })
}

fn cframe(value: &Value) -> Option<CFrame> {
    let n = numbers::<12>(value)?.map(|v| v as f32);
    Some(CFrame::new(
        Vector3::new(n[0], n[1], n[2]),
        Matrix3::new(Vector3::new(n[3], n[4], n[5]), Vector3::new(n[6], n[7], n[8]), Vector3::new(n[9], n[10], n[11])),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn implicit_values_take_the_property_type() {
        assert_eq!(property("Part", "Size", &json!([1, 2, 3])), Ok(Vector3::new(1.0, 2.0, 3.0).into()));
        assert_eq!(property("Part", "Color", &json!([1, 0, 0])), Ok(Color3::new(1.0, 0.0, 0.0).into()));
        assert_eq!(property("Part", "Anchored", &json!(true)), Ok(Variant::Bool(true)));
        assert_eq!(property("IntValue", "Value", &json!(12)), Ok(Variant::Int64(12)));
        let grass = database().enums["Material"].items["Grass"];
        assert_eq!(property("Part", "Material", &json!("Grass")), Ok(Enum::from_u32(grass).into()));
        assert_eq!(
            property("Frame", "Size", &json!([[1, 0], [0.5, 10]])),
            Ok(UDim2::new(UDim::new(1.0, 0), UDim::new(0.5, 10)).into())
        );
        let font = property("TextLabel", "FontFace", &json!({ "family": "rbxasset://x.json", "weight": "Bold" }));
        assert_eq!(font, Ok(Font::new("rbxasset://x.json", FontWeight::Bold, FontStyle::Normal).into()));
        assert!(property("Part", "Material", &json!("NotAMaterial")).is_err());
        assert!(property("Part", "NoSuchProperty", &json!(1)).is_err());
    }

    #[test]
    fn qualified_values_need_no_reflection() {
        assert_eq!(
            property("Part", "NoSuchProperty", &json!({ "Vector3": [1, 2, 3] })),
            Ok(Vector3::new(1.0, 2.0, 3.0).into())
        );
        assert_eq!(attribute(&json!(16)), Ok(Variant::Float64(16.0)));
        assert_eq!(attribute(&json!({ "Vector2": [1, 2] })), Ok(Vector2::new(1.0, 2.0).into()));
        assert!(attribute(&json!([1, 2])).is_err());
    }
}
