//contents of value.rs
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::fs::File as StdFile;
use std::net::TcpStream;
use std::rc::Rc;

use crate::wide_int::WideInt;
use crate::types::Type;

/// Hashes `value` consistently with `Value`'s `PartialEq` (equal values hash equally; the hash may
/// ignore detail such as generic type arguments). Returns `false` for values that have no hash
/// (functions, files, iterators, maps...), which a `ValueMap` stores without indexing.
fn hash_value<H: Hasher>(value: &Value, state: &mut H) -> bool {
    match value {
        Value::Number(number) => {
            0u8.hash(state);
            number.hash(state);
        }
        Value::Wide(wide) => {
            1u8.hash(state);
            format!("{:?}", wide).hash(state);
        }
        Value::Float(number) => {
            2u8.hash(state);
            // `0.0 == -0.0`, so both must hash alike.
            let normalised = if *number == 0.0 { 0.0f64 } else { *number };
            normalised.to_bits().hash(state);
        }
        Value::String(text) => {
            3u8.hash(state);
            text.hash(state);
        }
        Value::Boolean(flag) => {
            4u8.hash(state);
            flag.hash(state);
        }
        Value::None => 5u8.hash(state),
        Value::Option(None) => 6u8.hash(state),
        Value::Option(Some(inner)) => {
            7u8.hash(state);
            return hash_value(inner, state);
        }
        Value::Tuple(items) | Value::Array(items) => {
            8u8.hash(state);
            items.len().hash(state);
            for item in items {
                if !hash_value(item, state) {
                    return false;
                }
            }
        }
        Value::Enum {
            enum_name,
            variant,
            values,
            ..
        } => {
            9u8.hash(state);
            enum_name.hash(state);
            variant.hash(state);
            values.len().hash(state);
            for item in values {
                if !hash_value(item, state) {
                    return false;
                }
            }
        }
        Value::Struct { name, fields, .. } => {
            10u8.hash(state);
            name.hash(state);
            fields.len().hash(state);
            // Field order is irrelevant to equality, so combine the field hashes commutatively.
            let mut combined = 0u64;
            for (field, item) in fields {
                let mut hasher = DefaultHasher::new();
                field.hash(&mut hasher);
                if !hash_value(item, &mut hasher) {
                    return false;
                }
                combined ^= hasher.finish();
            }
            combined.hash(state);
        }
        _ => return false,
    }
    true
}

/// An insertion-ordered hash map from `Value` keys to `Value`s.
///
/// Lookup, insertion and removal are O(1) on average. Entries live in `slots` in insertion order
/// (a removed entry leaves a tombstone, and the slots are compacted once at least half of them are
/// tombstones); `buckets` maps a key's hash to the slots holding keys with that hash. Keys that
/// cannot be hashed (`hash_value` returns `false`) are kept in `unhashed` and found by scanning
/// just that list.
#[derive(Debug, Clone, Default)]
pub struct ValueMap {
    slots: Vec<Option<(Value, Value)>>,
    buckets: HashMap<u64, Vec<usize>>,
    unhashed: Vec<usize>,
    live: usize,
}

impl ValueMap {
    pub fn new() -> Self {
        ValueMap::default()
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    fn hash_of(key: &Value) -> Option<u64> {
        let mut hasher = DefaultHasher::new();
        if hash_value(key, &mut hasher) {
            Some(hasher.finish())
        } else {
            None
        }
    }

    fn position(&self, key: &Value) -> Option<usize> {
        let candidates: &[usize] = match Self::hash_of(key) {
            Some(hash) => self.buckets.get(&hash)?,
            None => &self.unhashed,
        };
        candidates.iter().copied().find(|&slot| {
            self.slots[slot]
                .as_ref()
                .is_some_and(|(stored, _)| stored == key)
        })
    }

    pub fn get(&self, key: &Value) -> Option<&Value> {
        let slot = self.position(key)?;
        self.slots[slot].as_ref().map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &Value) -> bool {
        self.position(key).is_some()
    }

    /// Inserts or replaces; returns the previous value. A replaced entry keeps its position.
    pub fn insert(&mut self, key: Value, value: Value) -> Option<Value> {
        if let Some(slot) = self.position(&key) {
            let entry = self.slots[slot].as_mut().expect("a live slot");
            return Some(std::mem::replace(&mut entry.1, value));
        }
        let slot = self.slots.len();
        match Self::hash_of(&key) {
            Some(hash) => self.buckets.entry(hash).or_default().push(slot),
            None => self.unhashed.push(slot),
        }
        self.slots.push(Some((key, value)));
        self.live += 1;
        None
    }

    pub fn remove(&mut self, key: &Value) -> Option<Value> {
        let slot = self.position(key)?;
        let (stored_key, value) = self.slots[slot].take()?;
        match Self::hash_of(&stored_key) {
            Some(hash) => {
                if let Some(list) = self.buckets.get_mut(&hash) {
                    list.retain(|&candidate| candidate != slot);
                    if list.is_empty() {
                        self.buckets.remove(&hash);
                    }
                }
            }
            None => self.unhashed.retain(|&candidate| candidate != slot),
        }
        self.live -= 1;
        if self.slots.len() > 32 && self.live * 2 < self.slots.len() {
            self.compact();
        }
        Some(value)
    }

    pub fn clear(&mut self) {
        *self = ValueMap::new();
    }

    fn compact(&mut self) {
        let pairs: Vec<(Value, Value)> = std::mem::take(&mut self.slots)
            .into_iter()
            .flatten()
            .collect();
        self.buckets.clear();
        self.unhashed.clear();
        self.live = 0;
        for (key, value) in pairs {
            self.insert(key, value);
        }
    }

    /// The entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.slots.iter().filter_map(|slot| slot.as_ref())
    }
}

impl PartialEq for ValueMap {
    /// Maps are equal when they hold the same keys with equal values, in any order.
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key).is_some_and(|found| found == value))
    }
}

impl FromIterator<(Value, Value)> for ValueMap {
    fn from_iter<I: IntoIterator<Item = (Value, Value)>>(pairs: I) -> Self {
        let mut map = ValueMap::new();
        for (key, value) in pairs {
            map.insert(key, value);
        }
        map
    }
}

impl From<Vec<(Value, Value)>> for ValueMap {
    fn from(pairs: Vec<(Value, Value)>) -> Self {
        pairs.into_iter().collect()
    }
}

impl IntoIterator for ValueMap {
    type Item = (Value, Value);
    type IntoIter = std::iter::Flatten<std::vec::IntoIter<Option<(Value, Value)>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.slots.into_iter().flatten()
    }
}

impl<'a> IntoIterator for &'a ValueMap {
    type Item = &'a (Value, Value);
    type IntoIter = std::vec::IntoIter<&'a (Value, Value)>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter().collect::<Vec<_>>().into_iter()
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    Number(i64),
    /// Integer outside the `i64` range (for example a `u64` above `i64::MAX`, or a
    /// 128-bit value). Canonical form: values that fit `i64` are always `Number`.
    Wide(WideInt),
    Float(f64),
    String(String),
    Boolean(bool),
    Array(Vec<Value>),
    Tuple(Vec<Value>),
    HashMap(ValueMap),
    Iterator(Vec<Value>),

    Struct {
        name: String,
        /// Concrete generic arguments inferred at construction time. Empty for
        /// non-generic structs and unknown only when runtime inference is impossible.
        type_arguments: Vec<Type>,
        fields: HashMap<String, Value>,
    },

    Enum {
        enum_name: String,
        variant: String,
        /// Concrete generic arguments inferred from the selected variant payload.
        type_arguments: Vec<Type>,
        values: Vec<Value>,
    },

    Option(Option<Box<Value>>),

    File(Rc<RefCell<Option<StdFile>>>),
    TcpStream(Rc<RefCell<Option<TcpStream>>>),
    Task(Box<Value>),

    /// A function value: the (possibly internal) symbol of a user function.
    Function(String),
    /// A first-class standard-library builtin, dispatched by its stable builtin name.
    Builtin(String),

    None,
}

impl Value {
    /// Canonical integer constructor: values that fit `i64` become `Number`,
    /// everything else becomes `Wide`. Always use this when building an integer
    /// from a `WideInt` so equal integers have equal representations.
    pub fn from_wide(value: WideInt) -> Value {
        match value.to_i64() {
            Some(number) => Value::Number(number),
            None => Value::Wide(value),
        }
    }

    /// Returns the exact integer value of `Number` and `Wide`, `None` otherwise.
    pub fn as_wide(&self) -> Option<WideInt> {
        match self {
            Value::Number(number) => Some(WideInt::from_i64(*number)),
            Value::Wide(wide) => Some(*wide),
            _ => None,
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Number(v) => write!(f, "{}", v),

            Value::Wide(v) => write!(f, "{}", v),

            Value::Float(v) => write!(f, "{}", v),

            Value::String(v) => write!(f, "{}", v),

            Value::Boolean(v) => write!(f, "{}", v),

            Value::Tuple(values) => {
                write!(f, "(")?;
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", value)?;
                }
                if values.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, ")")
            }

            Value::Array(values) => {
                write!(f, "[")?;

                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }

                    write!(f, "{}", value)?;
                }

                write!(f, "]")
            }

            Value::HashMap(entries) => {
                write!(f, "{{")?;
                for (i, (key, value)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}: {}", key, value)?;
                }
                write!(f, "}}")
            }

            Value::Iterator(values) => {
                write!(f, "Iterator[")?;
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", value)?;
                }
                write!(f, "]")
            }

            Value::Struct { name, fields, .. } => {
                write!(f, "{} {{ ", name)?;

                let mut entries: Vec<_> = fields.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));

                for (i, (field, value)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }

                    write!(f, "{}: {}", field, value)?;
                }

                write!(f, " }}")
            }

            Value::Enum {
                enum_name,
                variant,
                values,
                ..
            } => {
                write!(f, "{}::{}", enum_name, variant)?;

                if !values.is_empty() {
                    write!(f, "(")?;

                    for (i, value) in values.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }

                        write!(f, "{}", value)?;
                    }

                    write!(f, ")")?;
                }

                Ok(())
            }

            Value::Option(Some(value)) => write!(f, "Some({})", value),
            Value::Option(None) => write!(f, "None"),

            Value::File(_) => write!(f, "<file>"),
            Value::TcpStream(_) => write!(f, "<tcp-stream>"),
            Value::Task(value) => write!(f, "Task({})", value),

            Value::Function(symbol) => {
                write!(f, "<function {}>", crate::function_values::display_name(symbol))
            }
            Value::Builtin(name) => write!(f, "<builtin {}>", name),

            Value::None => write!(f, "none"),
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Wide(a), Value::Wide(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Boolean(a), Value::Boolean(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Tuple(a), Value::Tuple(b)) => a == b,
            (Value::HashMap(a), Value::HashMap(b)) => a == b,
            (Value::Iterator(a), Value::Iterator(b)) => a == b,
            (
                Value::Struct {
                    name: an,
                    type_arguments: at,
                    fields: af,
                },
                Value::Struct {
                    name: bn,
                    type_arguments: bt,
                    fields: bf,
                },
            ) => an == bn && at == bt && af == bf,
            (
                Value::Enum {
                    enum_name: ae,
                    variant: av,
                    type_arguments: at,
                    values: ax,
                },
                Value::Enum {
                    enum_name: be,
                    variant: bv,
                    type_arguments: bt,
                    values: bx,
                },
            ) => ae == be && av == bv && at == bt && ax == bx,
            (Value::Option(a), Value::Option(b)) => a == b,
            (Value::None, Value::None) => true,
            (Value::File(a), Value::File(b)) => Rc::ptr_eq(a, b),
            (Value::TcpStream(a), Value::TcpStream(b)) => Rc::ptr_eq(a, b),
            (Value::Task(a), Value::Task(b)) => a == b,
            (Value::Builtin(a), Value::Builtin(b)) => a == b,
            _ => false,
        }
    }
}

#[cfg(test)]
mod value_map_tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::String(value.to_string())
    }

    #[test]
    fn insert_replaces_in_place_and_get_finds_it() {
        let mut map = ValueMap::new();
        assert!(map.insert(text("a"), Value::Number(1)).is_none());
        assert!(map.insert(text("b"), Value::Number(2)).is_none());
        assert_eq!(map.insert(text("a"), Value::Number(10)), Some(Value::Number(1)));
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&text("a")), Some(&Value::Number(10)));
        let keys: Vec<Value> = map.iter().map(|(key, _)| key.clone()).collect();
        assert_eq!(keys, vec![text("a"), text("b")]);
    }

    #[test]
    fn remove_leaves_order_and_survives_compaction() {
        let mut map = ValueMap::new();
        for number in 0..200 {
            map.insert(Value::Number(number), Value::Number(number * 2));
        }
        for number in 0..150 {
            assert_eq!(map.remove(&Value::Number(number)), Some(Value::Number(number * 2)));
        }
        assert_eq!(map.len(), 50);
        assert!(map.get(&Value::Number(10)).is_none());
        assert_eq!(map.get(&Value::Number(199)), Some(&Value::Number(398)));
        let first: Vec<Value> = map.iter().take(2).map(|(key, _)| key.clone()).collect();
        assert_eq!(first, vec![Value::Number(150), Value::Number(151)]);
        map.insert(Value::Number(10), Value::Number(5));
        assert_eq!(map.get(&Value::Number(10)), Some(&Value::Number(5)));
    }

    #[test]
    fn equality_ignores_insertion_order() {
        let mut left = ValueMap::new();
        left.insert(text("x"), Value::Number(1));
        left.insert(text("y"), Value::Number(2));
        let mut right = ValueMap::new();
        right.insert(text("y"), Value::Number(2));
        right.insert(text("x"), Value::Number(1));
        assert_eq!(left, right);
        right.insert(text("x"), Value::Number(3));
        assert_ne!(left, right);
    }

    #[test]
    fn structured_and_unhashable_keys_are_supported() {
        let mut map = ValueMap::new();
        let tuple = Value::Tuple(vec![Value::Number(1), text("k")]);
        map.insert(tuple.clone(), Value::Number(7));
        assert_eq!(map.get(&tuple), Some(&Value::Number(7)));
        // An iterator value has no hash but does compare equal to itself, so it is stored in the
        // unhashed list and still found. (Function values never compare equal, even to
        // themselves, so they cannot be looked up by key, exactly as before the hash index.)
        let unhashable = Value::Iterator(vec![Value::Number(1), Value::Number(2)]);
        map.insert(unhashable.clone(), Value::Number(8));
        assert_eq!(map.get(&unhashable), Some(&Value::Number(8)));
        assert_eq!(map.remove(&unhashable), Some(Value::Number(8)));
        assert!(map.get(&unhashable).is_none());
        // 0.0 and -0.0 are equal keys.
        map.insert(Value::Float(0.0), Value::Number(1));
        assert_eq!(map.get(&Value::Float(-0.0)), Some(&Value::Number(1)));
    }
}
