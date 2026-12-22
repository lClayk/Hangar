//! A node's properties: values by name, sorted by name as the `BTreeMap` they were, in one vector.
//! A node holds a handful and a tree tens of thousands of nodes, and a map's node reserves room for
//! eleven properties of the largest kind whatever it holds. The names are the shared ones rbx-dom
//! uses, so a model's thousands of `Anchored` are one, and none is copied on the way in or out.

use rbx_dom_weak::Ustr;
use rbx_dom_weak::types::Variant;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Props(Vec<(Ustr, Variant)>);

/// `Props`' entries as a map's iterator gives them.
pub(crate) type Iter<'a> =
    std::iter::Map<std::slice::Iter<'a, (Ustr, Variant)>, fn(&'a (Ustr, Variant)) -> (&'a Ustr, &'a Variant)>;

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
    pub fn insert(&mut self, key: Ustr, value: Variant) -> Option<Variant> {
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
                self.0.insert(at, (key.into(), make()));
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

    pub fn keys(&self) -> impl Iterator<Item = &Ustr> {
        self.0.iter().map(|(name, _)| name)
    }
}

impl<'a> IntoIterator for &'a Props {
    type Item = (&'a Ustr, &'a Variant);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        fn pair((name, value): &(Ustr, Variant)) -> (&Ustr, &Variant) {
            (name, value)
        }
        self.0.iter().map(pair as fn(&'a (Ustr, Variant)) -> (&'a Ustr, &'a Variant))
    }
}

impl IntoIterator for Props {
    type Item = (Ustr, Variant);
    type IntoIter = std::vec::IntoIter<(Ustr, Variant)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// As a map collects: by name, and the last value given for a name wins.
impl FromIterator<(Ustr, Variant)> for Props {
    fn from_iter<I: IntoIterator<Item = (Ustr, Variant)>>(entries: I) -> Props {
        let mut entries: Vec<(Ustr, Variant)> = entries.into_iter().collect();
        entries.sort_by_key(|(name, _)| *name);
        entries.dedup_by(|later, kept| {
            let same = later.0 == kept.0;
            if same {
                std::mem::swap(later, kept);
            }
            same
        });
        Props(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_keep_one_value_per_name_in_name_order() {
        let mut props: Props = [("b", 1.0), ("a", 2.0), ("b", 3.0)]
            .into_iter()
            .map(|(name, value)| (name.into(), Variant::Float32(value)))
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
