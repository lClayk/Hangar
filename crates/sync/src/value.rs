//! Turns property and attribute values written in project, meta and JSON model files into typed
//! values, the way Rojo reads them: either fully qualified (`{"Vector3": [1, 2, 3]}`) or implicit
//! (`[1, 2, 3]`), where the property's type comes from the reflection database. Implicit forms
//! Argon writes and Rojo lacks (keypoint lists, BrickColor names, Faces as names, ...) read too.

use rbx_dom_weak::types::{
    Attributes, Axes, BinaryString, BrickColor, CFrame, Color3, Color3uint8, ColorSequence, Content, ContentId,
    CustomPhysicalProperties, Enum, Faces, Font, FontStyle, FontWeight, MaterialColors, Matrix3, NumberRange,
    NumberSequence, PhysicalProperties, Ray, Rect, Region3, Region3int16, SharedString, Tags, UDim, UDim2, Variant,
    VariantType, Vector2, Vector2int16, Vector3, Vector3int16,
};
use rbx_reflection::{DataType, PropertyDescriptor, PropertyKind, PropertySerialization, Scriptability};
use serde_json::{Map, Value};

use crate::props::Props;

pub(crate) fn database() -> &'static rbx_reflection::ReflectionDatabase<'static> {
    rbx_reflection_database::get().unwrap_or_else(|_| rbx_reflection_database::get_bundled())
}

/// Whether `class` is a Roblox service, so a project node named after it needs no `$className`.
pub(crate) fn is_service(class: &str) -> bool {
    database().classes.get(class).is_some_and(|c| c.tags.contains(&rbx_reflection::ClassTag::Service))
}

/// `class.property` and the class that declares it, looked up through its superclasses.
pub(crate) fn descriptor(class: &str, property: &str) -> Option<(&'static str, &'static PropertyDescriptor<'static>)> {
    let db = database();
    let mut current = db.classes.get(class);
    while let Some(descriptor) = current {
        if let Some(prop) = descriptor.properties.get(property) {
            return Some((descriptor.name, prop));
        }
        current = descriptor.superclass.and_then(|s| db.classes.get(s));
    }
    None
}

/// Whether `class` is `ancestor` or inherits from it.
pub(crate) fn is_a(class: &str, ancestor: &str) -> bool {
    let db = database();
    let mut current = db.classes.get(class);
    while let Some(descriptor) = current {
        if descriptor.name == ancestor {
            return true;
        }
        current = descriptor.superclass.and_then(|s| db.classes.get(s));
    }
    false
}

/// Whether Luau can set `class.property`, so an open Studio can take a new value of it.
pub(crate) fn scriptable(class: &str, property: &str) -> bool {
    descriptor(class, property).is_some_and(|(_, prop)| matches!(prop.scriptability, Scriptability::ReadWrite))
}

/// Whether scripts can neither read nor set `class.property` (`Workspace.RejectCharacterDeletions`):
/// place files hold it, but no Studio tool or sync reaches it in an open Studio.
pub fn unscriptable(class: &str, property: &str) -> bool {
    descriptor(class, property).is_some_and(|(_, prop)| matches!(prop.scriptability, Scriptability::None))
}

/// `value` of `class.property` as Studio's Properties window shows it, for the types a user sets
/// there by hand: an enum item's name, a bool, a number or a string. None for any other type.
pub(crate) fn shown(class: &str, property: &str, value: &Variant) -> Option<String> {
    match value {
        Variant::Enum(item) => {
            let Some(DataType::Enum(name)) = property_type(class, property) else { return None };
            let items = &database().enums.get(&name)?.items;
            items.iter().find(|(_, n)| **n == item.to_u32()).map(|(name, _)| name.to_string())
        }
        Variant::Bool(on) => Some(on.to_string()),
        Variant::Float32(n) => Some(n.to_string()),
        Variant::Float64(n) => Some(n.to_string()),
        Variant::Int32(n) => Some(n.to_string()),
        Variant::Int64(n) => Some(n.to_string()),
        Variant::String(text) => Some(text.clone()),
        _ => None,
    }
}

/// The type of `class.property`, looked up through its superclasses.
pub(crate) fn property_type(class: &str, property: &str) -> Option<DataType<'static>> {
    descriptor(class, property).map(|(_, prop)| prop.data_type.clone())
}

/// How place files save `prop`; None for an alias of another property.
fn serialization<'a>(prop: &'a PropertyDescriptor<'static>) -> Option<&'a PropertySerialization<'static>> {
    match &prop.kind {
        PropertyKind::Canonical { serialization } => Some(serialization),
        _ => None,
    }
}

/// Whether place files save `class.property` as itself: not an alias, nor a legacy property the
/// database migrates.
pub(crate) fn saved(class: &str, property: &str) -> bool {
    use PropertySerialization::{Serializes, SerializesAs};
    let saved_as = descriptor(class, property).and_then(|(_, prop)| serialization(prop));
    matches!(saved_as, Some(Serializes | SerializesAs(_)))
}

/// Whether place files save `class.property` but Luau cannot write it (a union's geometry,
/// `Model.Scale`), so only a new instance takes a new value.
pub(crate) fn saved_unwritable(class: &str, property: &str) -> bool {
    use PropertySerialization::{Serializes, SerializesAs};
    descriptor(class, property).is_some_and(|(_, prop)| {
        let saved = matches!(serialization(prop), Some(Serializes | SerializesAs(_)));
        saved && matches!(prop.scriptability, Scriptability::None | Scriptability::Custom)
    })
}

/// Whether place files keep `class.property`, a Color3, as a byte color (a part's `Color`, saved
/// as `Color3uint8`).
fn saved_as_bytes(class: &str, property: &str) -> bool {
    let saved_as = descriptor(class, property).and_then(|(_, prop)| match serialization(prop)? {
        PropertySerialization::SerializesAs(name) => Some(name),
        _ => None,
    });
    saved_as.is_some_and(|name| matches!(property_type(class, name), Some(DataType::Value(VariantType::Color3uint8))))
}

/// A property place files never save, which builds and patches would drop without a word, and
/// how a file's value of it is kept instead.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Unsaved {
    /// In the part's or attachment's `CFrame`: its position.
    Position,
    /// In the `CFrame`'s rotation, from degrees turned in Y, X, Z order (`Orientation`) or in X,
    /// Y, Z order (`Rotation`), as Roblox reads them.
    Orientation,
    Rotation,
    /// The same value under the name it saves as.
    Renamed(&'static str),
    /// `BaseScript.Enabled`, saved as `Disabled`.
    Negated(&'static str),
    /// `TextColor`, a BrickColor saved as the `TextColor3` color.
    Color(&'static str),
    /// `Model.WorldPivot`, saved as `WorldPivotData`.
    Pivot,
    /// Saved nowhere: an error naming it.
    Dropped,
}

/// How a file's `class.property` is kept when place files never save it; None when they do, or
/// for a service, whose properties the bridge sets one by one as they are.
fn unsaved(class: &str, property: &str) -> Option<Unsaved> {
    let (owner, prop) = descriptor(class, property)?;
    let saved = !matches!(serialization(prop), Some(PropertySerialization::DoesNotSerialize));
    if saved || is_service(class) {
        return None;
    }
    Some(match (owner, property) {
        ("BasePart" | "Attachment", "Position") => Unsaved::Position,
        ("BasePart" | "Attachment", "Orientation") => Unsaved::Orientation,
        ("BasePart" | "Attachment", "Rotation") => Unsaved::Rotation,
        ("Model", "WorldPivot") => Unsaved::Pivot,
        ("GuiObject", "Transparency") => Unsaved::Renamed("BackgroundTransparency"),
        ("Sound", "Pitch") => Unsaved::Renamed("PlaybackSpeed"),
        ("Humanoid", "Health") => Unsaved::Renamed("Health_XML"),
        ("BaseScript", "Enabled") => Unsaved::Negated("Disabled"),
        ("TextLabel" | "TextButton" | "TextBox", "TextColor") => Unsaved::Color("TextColor3"),
        _ => Unsaved::Dropped,
    })
}

/// The properties the files keep Studio's `class.key` in, as builds and patches name them, and
/// whether the one holds the same value under another name: itself when place files save it, or
/// what an alias, an unsaved or a migrated property is kept as (`Position` in `CFrame`, `BrickColor`
/// as `Color`, `Font` as `FontFace`). A Model's `WorldPivot` stays itself, as the hydrate compares
/// its saved pivot. None for one kept nowhere. Closing a lane checks an edit by these (see
/// `Tree::holds`).
pub(crate) fn saved_as(class: &str, key: &str) -> Option<(Vec<String>, bool)> {
    let (_, prop) = descriptor(class, key)?;
    if let PropertyKind::Alias { alias_for } = &prop.kind {
        return saved_as(class, alias_for);
    }
    let one = |name: &str, same: bool| Some((vec![name.to_string()], same));
    match unsaved(class, key) {
        Some(Unsaved::Position | Unsaved::Orientation | Unsaved::Rotation) => return one("CFrame", false),
        Some(Unsaved::Pivot) => return one(key, true),
        Some(Unsaved::Renamed(name)) => return one(name, true),
        Some(Unsaved::Negated(name) | Unsaved::Color(name)) => return one(name, false),
        Some(Unsaved::Dropped) => return None,
        None => {}
    }
    match serialization(prop)? {
        PropertySerialization::Migrate(migration) => {
            Some((migration.new_property_names().iter().map(|name| name.to_string()).collect(), false))
        }
        PropertySerialization::DoesNotSerialize => None,
        _ => one(key, true),
    }
}

/// A rotation from degrees about X, Y and Z, turned in Y, X, Z order (`yxz`) or X, Y, Z order.
fn rotation(degrees: Vector3, yxz: bool) -> Matrix3 {
    let [x, y, z] = [degrees.x, degrees.y, degrees.z].map(|d| f64::from(d).to_radians());
    let rx = [[1.0, 0.0, 0.0], [0.0, x.cos(), -x.sin()], [0.0, x.sin(), x.cos()]];
    let ry = [[y.cos(), 0.0, y.sin()], [0.0, 1.0, 0.0], [-y.sin(), 0.0, y.cos()]];
    let rz = [[z.cos(), -z.sin(), 0.0], [z.sin(), z.cos(), 0.0], [0.0, 0.0, 1.0]];
    let times = |a: [[f64; 3]; 3], b: [[f64; 3]; 3]| {
        let mut out = [[0.0; 3]; 3];
        for (i, row) in out.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    };
    let m = if yxz { times(times(ry, rx), rz) } else { times(times(rx, ry), rz) };
    let row = |r: [f64; 3]| Vector3::new(r[0] as f32, r[1] as f32, r[2] as f32);
    Matrix3::new(row(m[0]), row(m[1]), row(m[2]))
}

/// Keeps `value` of an unsaved `class.key` as the property that saves it, answering that one.
fn keep(class: &str, key: &str, how: Unsaved, value: Variant, props: &mut Props) -> Result<String, String> {
    let cframe = || match props.get("CFrame") {
        Some(Variant::CFrame(cframe)) => *cframe,
        _ => CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
    };
    let (saved, kept) = match (how, value) {
        (Unsaved::Position, Variant::Vector3(position)) => ("CFrame", CFrame { position, ..cframe() }.into()),
        (Unsaved::Orientation, Variant::Vector3(degrees)) => {
            ("CFrame", CFrame { orientation: rotation(degrees, true), ..cframe() }.into())
        }
        (Unsaved::Rotation, Variant::Vector3(degrees)) => {
            ("CFrame", CFrame { orientation: rotation(degrees, false), ..cframe() }.into())
        }
        (Unsaved::Pivot, Variant::CFrame(pivot)) => ("WorldPivotData", Variant::OptionalCFrame(Some(pivot))),
        (Unsaved::Renamed(saved), value) => (saved, value),
        (Unsaved::Negated(saved), Variant::Bool(on)) => (saved, Variant::Bool(!on)),
        (Unsaved::Color(saved), Variant::BrickColor(color)) => (saved, Color3::from(color.to_color3uint8()).into()),
        (Unsaved::Dropped, _) => {
            return Err(format!("{class}.{key} is not saved in place files, so files cannot set it"));
        }
        (_, value) => return Err(format!("{class}.{key} cannot take a {:?}", value.ty())),
    };
    props.insert(saved.to_string(), kept);
    Ok(saved.to_string())
}

/// Reads a file's properties for an instance of `class` into `props`, the way Rojo reads them.
/// Answers the keys set, and an error per property that fails, with its key. Builds and patches
/// carry only properties place files save, so one they never save is kept as the one that holds
/// it (`Position` and `Orientation` in `CFrame`, `Enabled` as `Disabled`), and one with no such
/// property is an error. A `CFrame` the file sets itself wins over `Position`, `Orientation` and
/// `Rotation`.
pub(crate) fn properties(
    class: &str,
    values: &Map<String, Value>,
    props: &mut Props,
) -> (Vec<String>, Vec<(String, String)>) {
    let (mut keys, mut errors) = (Vec::new(), Vec::new());
    let in_cframe =
        |key: &str| matches!(unsaved(class, key), Some(Unsaved::Position | Unsaved::Orientation | Unsaved::Rotation));
    // Into the CFrame last, rotation before position, so neither undoes the other.
    let mut order: Vec<&String> = values.keys().filter(|key| !in_cframe(key)).collect();
    if !values.contains_key("CFrame") {
        for wanted in [Unsaved::Rotation, Unsaved::Orientation, Unsaved::Position] {
            order.extend(values.keys().filter(|key| unsaved(class, key) == Some(wanted)));
        }
    }
    for key in order {
        let read = property(class, key, &values[key.as_str()]).and_then(|value| match unsaved(class, key) {
            Some(how) => keep(class, key, how, value, props),
            None => match migrated(class, key, &value) {
                // Kept as what it became, unless the file sets that too: then the new key wins.
                Some((names, value)) => {
                    for name in names.iter().filter(|name| !values.contains_key(**name)) {
                        props.insert(name.to_string(), value.clone());
                    }
                    Ok(names.first().map_or_else(|| key.clone(), |name| name.to_string()))
                }
                None => {
                    props.insert(key.clone(), value);
                    Ok(key.clone())
                }
            },
        });
        match read {
            Ok(saved) => keys.push(saved),
            Err(e) => errors.push((key.clone(), e)),
        }
    }
    keys.dedup();
    (keys, errors)
}

/// A legacy property the reflection database migrates (`Image` to `ImageContent`, `Font` to
/// `FontFace`, `BrickColor` to `Color`): the properties it became and its value as theirs, the way
/// a binary file read back has it, so a file's old key and Studio's new one name the same thing.
/// None for any other property, or a value the migration does not take.
fn migrated(class: &str, key: &str, value: &Variant) -> Option<(&'static [&'static str], Variant)> {
    let (_, prop) = descriptor(class, key)?;
    let Some(PropertySerialization::Migrate(migration)) = serialization(prop) else { return None };
    Some((migration.new_property_names(), migration.perform(value).ok()?))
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
    // Argon writes a color place files keep as bytes (a part's Color) as 0 to 255, and reads one
    // back so when any channel is above 1.
    if matches!(ty, DataType::Value(VariantType::Color3))
        && saved_as_bytes(class, property)
        && let Some(channels) = numbers::<3>(value).filter(|channels| channels.iter().any(|c| *c > 1.0))
    {
        let [r, g, b] = channels.map(|c| (c / 255.0) as f32);
        return Ok(Color3::new(r, g, b).into());
    }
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
    let variant = match qualified(value) {
        Some(variant) => variant,
        None => match value {
            Value::Bool(b) => Variant::Bool(*b),
            Value::Number(n) => Variant::Float64(n.as_f64().unwrap_or_default()),
            Value::String(s) => Variant::String(s.clone()),
            _ => {
                return Err(format!("attribute value {value} needs an explicit type, like {{\"Vector3\": [1, 2, 3]}}"));
            }
        },
    };
    let fits = matches!(
        variant,
        Variant::Bool(_)
            | Variant::Float64(_)
            | Variant::Float32(_)
            | Variant::Int32(_)
            | Variant::String(_)
            | Variant::UDim(_)
            | Variant::UDim2(_)
            | Variant::BrickColor(_)
            | Variant::Color3(_)
            | Variant::Vector2(_)
            | Variant::Vector3(_)
            | Variant::CFrame(_)
            | Variant::NumberSequence(_)
            | Variant::ColorSequence(_)
            | Variant::NumberRange(_)
            | Variant::Rect(_)
            | Variant::Font(_)
            | Variant::EnumItem(_)
    );
    match fits {
        true => Ok(variant),
        false => Err(format!("an attribute cannot hold a {:?}", variant.ty())),
    }
}

/// Why Roblox refuses `name` as an attribute name, if it does: at most 100 letters, digits and
/// underscores, not starting with "RBX".
fn bad_attribute_name(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.len() > 100 {
        Some("an attribute name has 1 to 100 characters")
    } else if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Some("an attribute name has only letters, digits and underscores")
    } else if name.starts_with("RBX") {
        Some("an attribute name cannot start with RBX")
    } else {
        None
    }
}

/// Resolves a map of attributes, collecting the ones that fail.
pub(crate) fn attributes<'a>(
    into: &mut Attributes,
    values: impl IntoIterator<Item = (&'a String, &'a Value)>,
    errors: &mut Vec<String>,
) {
    for (key, value) in values {
        match bad_attribute_name(key).map(str::to_string).map_or_else(|| attribute(value), Err) {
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

/// Two lists of `N` numbers, `[[1, 2, 3], [4, 5, 6]]`, as Argon writes a Ray or a Region3.
fn pair<const N: usize>(value: &Value) -> Option<[[f64; N]; 2]> {
    let [a, b] = value.as_array()?.as_slice() else { return None };
    Some([numbers::<N>(a)?, numbers::<N>(b)?])
}

fn vector3([x, y, z]: [f64; 3]) -> Vector3 {
    Vector3::new(x as f32, y as f32, z as f32)
}

fn vector3int16([x, y, z]: [f64; 3]) -> Vector3int16 {
    Vector3int16::new(x as i16, y as i16, z as i16)
}

/// Custom physical properties as an object of their components, as Argon writes them; without
/// `acousticAbsorption` it is 1, as in Roblox.
fn physical(map: &Map<String, Value>) -> Option<CustomPhysicalProperties> {
    let component = |key: &str| Some(map.get(key)?.as_f64()? as f32);
    let acoustic = match map.get("acousticAbsorption") {
        Some(value) => value.as_f64()? as f32,
        None => 1.0,
    };
    Some(CustomPhysicalProperties::new(
        component("density")?,
        component("friction")?,
        component("elasticity")?,
        component("frictionWeight")?,
        component("elasticityWeight")?,
        acoustic,
    ))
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
        // Argon writes an empty one as "null".
        VariantType::OptionalCFrame if value.as_str() == Some("null") => Variant::OptionalCFrame(None),
        VariantType::OptionalCFrame => Variant::OptionalCFrame(Some(cframe(value)?)),
        // Argon's forms, which Rojo has no implicit form for: lists of keypoints, names, nested
        // lists and plain strings.
        VariantType::ColorSequence => ColorSequence { keypoints: serde_json::from_value(value.clone()).ok()? }.into(),
        VariantType::NumberSequence => NumberSequence { keypoints: serde_json::from_value(value.clone()).ok()? }.into(),
        VariantType::PhysicalProperties => match value {
            Value::String(text) if text == "Default" => PhysicalProperties::Default,
            Value::Object(map) => PhysicalProperties::Custom(physical(map)?),
            _ => return None,
        }
        .into(),
        VariantType::BrickColor => match value {
            Value::String(name) => BrickColor::from_name(name)?,
            Value::Number(n) => BrickColor::from_number(u16::try_from(n.as_u64()?).ok()?)?,
            _ => return None,
        }
        .into(),
        VariantType::Faces => serde_json::from_value::<Faces>(value.clone()).ok()?.into(),
        VariantType::Axes => serde_json::from_value::<Axes>(value.clone()).ok()?.into(),
        VariantType::Ray => {
            pair::<3>(value).map(|[origin, direction]| Ray::new(vector3(origin), vector3(direction)))?.into()
        }
        VariantType::Region3 => pair::<3>(value).map(|[min, max]| Region3::new(vector3(min), vector3(max)))?.into(),
        VariantType::Region3int16 => {
            pair::<3>(value).map(|[min, max]| Region3int16::new(vector3int16(min), vector3int16(max)))?.into()
        }
        VariantType::SharedString => SharedString::new(value.as_str()?.as_bytes().to_vec()).into(),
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
                if bad_attribute_name(key).is_some() {
                    return None;
                }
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
    fn argons_implicit_forms_read_as_argon_writes_them() {
        use rbx_dom_weak::types::{ColorSequenceKeypoint, NumberSequenceKeypoint};
        let keypoints = json!([{ "time": 0, "color": [1, 0, 0] }, { "time": 1, "color": [0, 0, 1] }]);
        let colors = ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
            ],
        };
        assert_eq!(property("ParticleEmitter", "Color", &keypoints), Ok(colors.into()));
        let sizes = json!([{ "time": 0, "value": 1, "envelope": 0 }, { "time": 1, "value": 2, "envelope": 0.5 }]);
        let point = NumberSequenceKeypoint::new;
        let sizes_read = NumberSequence { keypoints: vec![point(0.0, 1.0, 0.0), point(1.0, 2.0, 0.5)] };
        assert_eq!(property("ParticleEmitter", "Size", &sizes), Ok(sizes_read.into()));

        assert_eq!(
            property("Part", "CustomPhysicalProperties", &json!("Default")),
            Ok(PhysicalProperties::Default.into())
        );
        let custom =
            json!({ "density": 0.5, "friction": 1, "elasticity": 0, "frictionWeight": 50, "elasticityWeight": 25 });
        let custom_read = CustomPhysicalProperties::new(0.5, 1.0, 0.0, 50.0, 25.0, 1.0);
        assert_eq!(
            property("Part", "CustomPhysicalProperties", &custom),
            Ok(PhysicalProperties::Custom(custom_read).into())
        );

        let blue = BrickColor::from_name("Electric blue").unwrap();
        assert_eq!(property("SpawnLocation", "TeamColor", &json!("Electric blue")), Ok(blue.into()));
        assert_eq!(
            property("SpawnLocation", "TeamColor", &json!(1032)),
            Ok(BrickColor::from_number(1032).unwrap().into())
        );
        assert!(property("SpawnLocation", "TeamColor", &json!("Not a color")).is_err());

        let (top_front, x_z) = (Faces::from_bits(2 | 32).unwrap(), Axes::from_bits(1 | 4).unwrap());
        assert_eq!(property("Handles", "Faces", &json!(["Top", "Front"])), Ok(top_front.into()));
        assert_eq!(property("ArcHandles", "Axes", &json!(["X", "Z"])), Ok(x_z.into()));

        let region = Region3int16::new(Vector3int16::new(0, 0, 0), Vector3int16::new(4, 8, 4));
        assert_eq!(property("Terrain", "MaxExtents", &json!([[0, 0, 0], [4, 8, 4]])), Ok(region.into()));
        assert_eq!(
            property("Model", "WorldPivotData", &json!("null")),
            Ok(Variant::OptionalCFrame(None)),
            "an empty OptionalCFrame"
        );

        // A part's Color is saved as bytes: Argon writes it 0 to 255, and anything above 1 reads so.
        let grey = property("Part", "Color", &json!([163, 162, 165])).unwrap();
        assert_eq!(grey, Color3::new(163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0).into());
        assert_eq!(property("Part", "Color", &json!([1, 0.5, 0])), Ok(Color3::new(1.0, 0.5, 0.0).into()));
        // A float color kept as floats stays as written.
        assert_eq!(property("Lighting", "Ambient", &json!([2, 0, 0])), Ok(Color3::new(2.0, 0.0, 0.0).into()));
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

    #[test]
    fn attributes_roblox_refuses_are_errors() {
        let values = json!({ "Max Health": 1, "RBXSpeed": 1, "Small": { "Vector3int16": [1, 2, 3] }, "Max_Health": 1 });
        let (mut into, mut errors) = (Attributes::new(), Vec::new());
        attributes(&mut into, values.as_object().unwrap(), &mut errors);
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert_eq!(into.len(), 1);
    }

    #[test]
    fn properties_place_files_never_save_are_kept_as_the_ones_they_do() {
        let read = |class: &str, values: Value| {
            let mut props = Props::default();
            let (keys, errors) = properties(class, values.as_object().unwrap(), &mut props);
            (keys, errors, props)
        };
        let part = json!({ "Position": [1, 2, 3], "Orientation": [0, 90, 0], "Anchored": true });
        let (keys, errors, props) = read("Part", part);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(keys, ["Anchored", "CFrame"]);
        let Some(Variant::CFrame(cframe)) = props.get("CFrame") else { panic!("a CFrame: {props:?}") };
        assert_eq!(cframe.position, Vector3::new(1.0, 2.0, 3.0));
        // Turned 90 degrees about Y, its X axis points along Z.
        let o = cframe.orientation;
        assert!((o.x.z - 1.0).abs() < 1e-6 && (o.z.x + 1.0).abs() < 1e-6 && (o.y.y - 1.0).abs() < 1e-6, "{o:?}");

        let (_, _, props) = read("Script", json!({ "Enabled": false }));
        assert_eq!(props.get("Disabled"), Some(&Variant::Bool(true)));
        let (_, errors, props) = read("WeldConstraint", json!({ "Enabled": false }));
        assert!(errors[0].1.contains("not saved") && props == Props::default(), "{errors:?}");
        // A service's go to the bridge, which sets them one by one.
        let (keys, _, _) = read("Workspace", json!({ "FilteringEnabled": true }));
        assert_eq!(keys, ["FilteringEnabled"]);

        // A legacy key reads as what it became, as a binary file read back has it.
        let (keys, _, props) = read("ImageLabel", json!({ "Image": "rbxassetid://1" }));
        assert_eq!(keys, ["ImageContent"]);
        assert_eq!(props.get("ImageContent"), Some(&Content::from_uri("rbxassetid://1").into()));
        assert!(!props.contains_key("Image"));
        // Beside the new key, the new key wins.
        let family = "rbxasset://fonts/families/Ubuntu.json";
        let (_, errors, props) = read("TextLabel", json!({ "Font": "Arial", "FontFace": { "family": family } }));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(props.get("FontFace"), Some(&Font::regular(family).into()));
        assert!(!props.contains_key("Font"));
    }
}
