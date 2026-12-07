//! A node's properties: values by name, sorted by name as the `BTreeMap` they were, in one vector.
//! A node holds a handful and a tree tens of thousands of nodes, and a map's node reserves room for
//! eleven properties of the largest kind whatever it holds.

use rbx_dom_weak::types::Variant;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Props(Vec<(String, Variant)>);

/// `Props`' entries as a map's iterator gives them.
pub(crate) type Iter<'a> =
    std::iter::Map<std::slice::Iter<'a, (String, Variant)>, fn(&'a (String, Variant)) -> (&'a String, &'a Variant)>;

impl Props {
    fn find(&self, key: &str) -> Result<usize, usize> {
        self.0.binary_search_by(|(name, _)| name.as_str().cmp(key))
    }

    pub fn get(&self, key: &str) -> Option<&Variant> {
        self.find(key).ok().map(|at| &self.0[at].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Variant> {
        self.find(key).ok().map(|at| &mut self.0[at].1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.find(key).is_ok()
    }

    /// Sets `key` to `value`, answering the value it had.
    pub fn insert(&mut self, key: String, value: Variant) -> Option<Variant> {
        match self.find(&key) {
            Ok(at) => Some(std::mem::replace(&mut self.0[at].1, value)),
            Err(at) => {
                self.0.insert(at, (key, value));
                None
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Variant> {
        self.find(key).ok().map(|at| self.0.remove(at).1)
    }

    /// The value of `key`, set to what `make` gives first when it has none.
    pub fn get_or_insert_with(&mut self, key: &str, make: impl FnOnce() -> Variant) -> &mut Variant {
        let at = match self.find(key) {
            Ok(at) => at,
            Err(at) => {
                self.0.insert(at, (key.to_string(), make()));
                at
            }
        };
        &mut self.0[at].1
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Each name with its value, by name.
    pub fn iter(&self) -> Iter<'_> {
        self.into_iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.iter().map(|(name, _)| name)
    }
}

impl<'a> IntoIterator for &'a Props {
    type Item = (&'a String, &'a Variant);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        fn pair<'b>((name, value): &'b (String, Variant)) -> (&'b String, &'b Variant) {
            (name, value)
        }
        self.0.iter().map(pair as fn(&'a (String, Variant)) -> (&'a String, &'a Variant))
    }
}

impl IntoIterator for Props {
    type Item = (String, Variant);
    type IntoIter = std::vec::IntoIter<(String, Variant)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// As a map collects: by name, and the last value given for a name wins.
impl FromIterator<(String, Variant)> for Props {
    fn from_iter<I: IntoIterator<Item = (String, Variant)>>(entries: I) -> Props {
        let mut props = Props::default();
        for (name, value) in entries {
            props.insert(name, value);
        }
        props
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_keep_one_value_per_name_in_name_order() {
        let mut props: Props = [("b", 1.0), ("a", 2.0), ("b", 3.0)]
            .into_iter()
            .map(|(name, value)| (name.to_string(), Variant::Float32(value)))
            .collect();
        assert_eq!(props.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(props.get("b"), Some(&Variant::Float32(3.0)), "the last value wins");
        assert_eq!(props.insert("c".into(), Variant::Bool(true)), None);
        assert_eq!(props.insert("a".into(), Variant::Bool(false)), Some(Variant::Float32(2.0)));
        assert_eq!(props.remove("b"), Some(Variant::Float32(3.0)));
        assert!(!props.contains_key("b"));
        assert_eq!(props.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["a", "c"]);
    }
}
