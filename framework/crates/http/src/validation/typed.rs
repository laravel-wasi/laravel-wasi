use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::{Saturating, Wrapping};

use indexmap::IndexMap;
use serde::de::{self, DeserializeOwned, DeserializeSeed, Visitor};

use super::messages::Message;
use super::{InvalidInput, Sometimes};
use crate::http::input::{InputObject, InputValue};

const MAX_ERRORS: usize = 1000;
const MAX_READINGS: usize = 256;

/// Why a field failed typed decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeFailure {
    /// The field was missing or `null` for a non-optional type.
    MissingOrNull,
    /// The submitted value couldn't decode into the field's Rust type.
    TypeMismatch,
}

/// One decoding failure recorded before presentation (`label` / `invalid`) is applied.
#[derive(Clone, Debug)]
pub struct DecodeError {
    pub path: Vec<String>,
    pub message: Message,
    pub kind: DecodeFailure,
}

impl DecodeError {
    pub fn key(&self) -> String {
        key(&self.path)
    }
}

/// The result of decoding request or query input before running validation rules.
#[derive(Debug)]
pub struct DecodeOutcome<T> {
    /// The decoded `T`, including when sibling fields failed and were recovered via placeholders.
    pub value: Option<T>,
    /// Unformatted decode errors in discovery order.
    pub errors: Vec<DecodeError>,
    /// Dotted paths that failed decoding, so rules skip placeholder values at those paths.
    pub failed_paths: HashMap<String, DecodeFailure>,
    /// Input-tree paths where `Password` was encountered during decoding.
    pub passwords: Vec<Vec<String>>,
}

/// The most values read, over every reading. Each reading reads the input
/// again, so a large input missing many fields would otherwise be read
/// hundreds of times. Past this limit, the fields found so far are reported. An
/// input of up to 1,024 values is never cut short.
const MAX_VALUES_READ: usize = MAX_READINGS * 1024;

/// The text a placeholder offers in place of a value that failed, one per reading. Serde reports
/// only a struct's first missing field, so a placeholder must decode for the fields after it to be
/// read. The empty text suits most types, and the rest are zero values of common types that parse
/// text: numbers and decimals, dates, timestamps, times, UUIDs, ULIDs, IP addresses, and spans. The
/// field's own error is already recorded, so a placeholder never makes input valid...
const PLACEHOLDER_TEXT: [&str; 11] = [
    "",
    "0",
    "1970-01-01",
    "1970-01-01T00:00:00Z",
    "00:00:00",
    "1970-01-01T00:00:00",
    "00000000-0000-0000-0000-000000000000",
    "00000000000000000000000000",
    "0.0.0.0",
    "::",
    "PT0S",
];

pub fn deserialize_input<T: DeserializeOwned>(input: &InputObject) -> Result<T, InvalidInput> {
    read(Slot::Object(input), &default_message).0
}

pub fn deserialize_input_passwords<T: DeserializeOwned>(
    input: &InputObject,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Object(input), &default_message)
}

pub fn deserialize<T: DeserializeOwned>(value: &InputValue) -> Result<T, InvalidInput> {
    read(Slot::Value(value), &default_message).0
}

pub fn deserialize_passwords<T: DeserializeOwned>(value: &InputValue) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    read(Slot::Value(value), &default_message)
}

pub fn deserialize_value<T: DeserializeOwned>(value: &InputValue) -> Result<T, Message> {
    let outcome = decode_slot::<T>(Slot::Value(value));
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return Ok(value);
    }
    Err(outcome
        .errors
        .into_iter()
        .next()
        .map_or_else(|| Message::rule("invalid"), |error| error.message))
}

pub fn deserialize_value_with_passwords<T: DeserializeOwned>(
    value: &InputValue,
) -> (Result<T, Message>, Vec<Vec<String>>) {
    let outcome = decode_slot::<T>(Slot::Value(value));
    let passwords = outcome.passwords;
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), passwords);
    }
    let error = outcome
        .errors
        .into_iter()
        .next()
        .map_or_else(|| Message::rule("invalid"), |error| error.message);
    (Err(error), passwords)
}

pub fn decode_for_validation<T: DeserializeOwned>(input: &InputObject) -> DecodeOutcome<T> {
    decode_slot(Slot::Object(input))
}

pub fn deserialize_key<K: DeserializeOwned>(key: &str) -> Result<K, Failure> {
    if is_ulid_target::<K>() && !super::text::ulid(key) {
        return Err(Failure::new(Kind::Invalid));
    }
    if is_decimal_target::<K>() && crate::numeric::validate_decimal_text(key).is_err() {
        return Err(Failure::new(Kind::Invalid));
    }
    K::deserialize(Key(key))
}

fn default_message(path: &[String], message: &Message) -> String {
    message.default_message(&key(path))
}

fn is_wrapped_target<T>(target: &str) -> bool {
    fn peel_prefix<'a>(name: &'a str, wrapper_example: &str) -> Option<&'a str> {
        let open = wrapper_example.find('<')?;
        let prefix = &wrapper_example[..=open];
        let inner = name.strip_prefix(prefix)?.strip_suffix('>')?;
        if let Some((_, rest)) = inner.split_once(',')
            && inner.trim_start().starts_with('\'')
        {
            return Some(rest.trim());
        }
        Some(inner.trim())
    }

    let mut name = std::any::type_name::<T>();
    loop {
        if name == target {
            return true;
        }
        if let Some(inner) = peel_prefix(name, std::any::type_name::<std::marker::PhantomData<()>>())
            .or_else(|| peel_prefix(name, std::any::type_name::<Option<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Box<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Arc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::rc::Rc<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Cell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<RefCell<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::Mutex<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::sync::RwLock<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Wrapping<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Saturating<()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<std::borrow::Cow<'static, ()>>()))
            .or_else(|| peel_prefix(name, std::any::type_name::<Sometimes<()>>()))
        {
            name = inner;
            continue;
        }
        return false;
    }
}

fn is_ulid_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<ulid::Ulid>())
}

fn is_decimal_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::numeric::Decimal>())
        || is_wrapped_target::<T>(crate::numeric::bigdecimal_type_name())
}

fn is_password_target<T>() -> bool {
    is_wrapped_target::<T>(std::any::type_name::<crate::hash::Password>())
}

fn is_decimal_output<T>() -> bool {
    let name = std::any::type_name::<T>();
    name == std::any::type_name::<crate::numeric::Decimal>() || name == crate::numeric::bigdecimal_type_name()
}

fn check_ulid_slot(slot: Slot<'_>) -> Result<(), Failure> {
    if let Slot::Value(InputValue::String(text)) = slot
        && !super::text::ulid(text)
    {
        return Err(Failure::new(Kind::Invalid));
    }
    Ok(())
}

fn check_decimal_slot(slot: Slot<'_>) -> Result<(), Failure> {
    match slot {
        Slot::Value(InputValue::String(text)) if crate::numeric::validate_decimal_text(text).is_err() => {
            Err(Failure::new(Kind::Invalid))
        }
        Slot::Value(InputValue::Number(number)) if crate::numeric::validate_decimal_text(number.as_str()).is_err() => {
            Err(Failure::new(Kind::Invalid))
        }
        _ => Ok(()),
    }
}

fn read<T: DeserializeOwned>(
    slot: Slot<'_>,
    format: &dyn Fn(&[String], &Message) -> String,
) -> (Result<T, InvalidInput>, Vec<Vec<String>>) {
    let outcome = decode_slot::<T>(slot);
    if outcome.errors.is_empty()
        && let Some(value) = outcome.value
    {
        return (Ok(value), outcome.passwords);
    }
    let mut invalid = InvalidInput::new();
    for error in outcome.errors {
        if invalid.is_full() {
            break;
        }
        let field = key(&error.path);
        invalid.add(field, format(&error.path, &error.message));
    }
    (Err(invalid), outcome.passwords)
}

fn decode_slot<T: DeserializeOwned>(slot: Slot<'_>) -> DecodeOutcome<T> {
    let mut value = None;
    let (completed, errors, failed_paths, passwords) = read_with(slot, &mut |input, probe| {
        if is_ulid_target::<T>() {
            check_ulid_slot(input.slot)?;
        }
        if is_decimal_target::<T>() {
            check_decimal_slot(input.slot)?;
        }
        let decoded = T::deserialize(input)?;
        if !probe {
            value = Some(decoded);
        }
        Ok(())
    });

    DecodeOutcome {
        value: completed
            .then(|| value.unwrap_or_else(|| unreachable!("a reading that succeeds deserialized the value"))),
        errors,
        failed_paths,
        passwords,
    }
}

/// Read the input with `deserialize` until a reading succeeds or a failure can't be worked around.
/// It names no type to read, so it compiles once for every type.
fn read_with(
    slot: Slot<'_>,
    deserialize: &mut dyn for<'a, 's> FnMut(Input<'a, 's>, bool) -> Result<(), Failure>,
) -> (bool, Vec<DecodeError>, HashMap<String, DecodeFailure>, Vec<Vec<String>>) {
    let mut failed: IndexMap<Vec<String>, Failed> = IndexMap::new();
    let mut password_paths: Vec<Vec<String>> = Vec::new();
    let values_read = Cell::new(0);

    loop {
        let state = State {
            errors: RefCell::new(Vec::new()),
            error_fields: RefCell::new(HashSet::new()),
            failed_paths: RefCell::new(HashMap::new()),
            served: RefCell::new(None),
            password_paths: RefCell::new(Vec::new()),
            failed: &failed,
            values_read: &values_read,
        };
        let input = Input {
            slot,
            path: Vec::new(),
            input_path: Vec::new(),
            mismatched_ancestor: None,
            state: &state,
        };

        let reading = deserialize(input, false);
        record_direct_passwords(state.password_paths.into_inner(), &mut password_paths);

        let failure = match reading {
            Ok(()) => {
                return (
                    true,
                    state.errors.into_inner(),
                    state.failed_paths.into_inner(),
                    password_paths,
                );
            }
            Err(failure) => failure,
        };

        let served = state.served.into_inner();
        let mut errors = state.errors.into_inner();
        let error_fields = state.error_fields.into_inner();
        let mut failed_paths = state.failed_paths.into_inner();
        let skip_immediately = matches!(failure.kind, Kind::Duplicate);
        let (path, message, kind) = failure.resolve();
        let under_skipped = failed
            .iter()
            .any(|(failed, entry)| entry.skip && path.starts_with(failed));
        let can_read_again =
            !path.is_empty() && !under_skipped && failed.len() < MAX_READINGS && values_read.get() < MAX_VALUES_READ;

        match failed.get_mut(&path) {
            None if can_read_again => {
                let (message, kind) = errors
                    .iter()
                    .find(|error| error.path == path)
                    .map_or((message, kind), |error| (error.message.clone(), error.kind));
                failed.insert(
                    path,
                    Failed {
                        message,
                        kind,
                        attempt: 0,
                        skip: skip_immediately,
                    },
                );
            }
            Some(entry) if !entry.skip => {
                let alternatives = served
                    .filter(|(at, _)| *at == path)
                    .map_or(1, |(_, alternatives)| alternatives);
                if entry.attempt + 1 < alternatives && values_read.get() < MAX_VALUES_READ {
                    entry.attempt += 1;
                } else {
                    entry.skip = true;
                }
            }
            entry => {
                let (message, kind) = entry.map_or((message, kind), |entry| (entry.message.clone(), entry.kind));
                let reported = (0..=path.len()).any(|len| error_fields.contains(&key(&path[..len])));
                if !reported && error_fields.len() < MAX_ERRORS {
                    let field_key = key(&path);
                    failed_paths.entry(field_key).or_insert(kind);
                    errors.push(DecodeError { path, message, kind });
                }
                return (false, errors, failed_paths, password_paths);
            }
        }
    }
}

fn record_direct_passwords(paths: Vec<Vec<String>>, out: &mut Vec<Vec<String>>) {
    for path in paths {
        if !path.is_empty() && !out.contains(&path) {
            out.push(path);
        }
    }
}

struct Failed {
    message: Message,
    kind: DecodeFailure,
    /// Which placeholder the next reading offers in place of the value...
    attempt: usize,
    /// Whether the next reading leaves the value out, once no placeholder decodes...
    skip: bool,
}

struct State<'f> {
    errors: RefCell<Vec<DecodeError>>,
    error_fields: RefCell<HashSet<String>>,
    failed_paths: RefCell<HashMap<String, DecodeFailure>>,
    /// The last placeholder a type read, by its path, and how many values it can offer...
    served: RefCell<Option<(Vec<String>, usize)>>,
    /// Input-tree paths where `Password` was deserialized during this reading...
    password_paths: RefCell<Vec<Vec<String>>>,
    failed: &'f IndexMap<Vec<String>, Failed>,
    values_read: &'f Cell<usize>,
}

impl State<'_> {
    fn record(&self, path: &[String], message: &Message, kind: DecodeFailure) {
        let field = key(path);
        self.failed_paths.borrow_mut().entry(field.clone()).or_insert(kind);
        let mut fields = self.error_fields.borrow_mut();
        if !fields.contains(&field) && fields.len() >= MAX_ERRORS {
            return;
        }
        fields.insert(field);
        self.errors.borrow_mut().push(DecodeError {
            path: path.to_vec(),
            message: message.clone(),
            kind,
        });
    }

    fn record_password(&self, path: &[String]) {
        if path.is_empty() {
            return;
        }
        let mut paths = self.password_paths.borrow_mut();
        if !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_vec());
        }
    }

    fn failed(&self, path: &[String]) -> Option<&Failed> {
        self.failed.get(path)
    }
}

fn key(path: &[String]) -> String {
    if path.is_empty() {
        "input".to_owned()
    } else {
        path.join(".")
    }
}

#[derive(Clone, Copy)]
enum Slot<'a> {
    Value(&'a InputValue),
    Object(&'a InputObject),
    /// A stand-in for a value that failed, with its attempt: the index into [`PLACEHOLDER_TEXT`]...
    Placeholder(usize),
}

struct Input<'a, 's> {
    slot: Slot<'a>,
    path: Vec<String>,
    /// Exact segment path inside the raw input tree (includes externally tagged enum variant keys)...
    input_path: Vec<String>,
    /// Prefix length of `input_path` whose shape mismatched and fell back to placeholders...
    mismatched_ancestor: Option<usize>,
    state: &'s State<'s>,
}

impl<'a> Input<'a, '_> {
    fn child(&self, segment: impl Into<String>, slot: Slot<'a>) -> Self {
        self.state.values_read.set(self.state.values_read.get() + 1);

        let segment = segment.into();
        let mut path = self.path.clone();
        path.push(segment.clone());
        let mut input_path = self.input_path.clone();
        input_path.push(segment);
        Input {
            slot,
            path,
            input_path,
            mismatched_ancestor: self.mismatched_ancestor,
            state: self.state,
        }
    }

    fn mismatch(&self, message: Message) {
        let (message, kind) = match self.slot {
            Slot::Value(InputValue::Null) => (Message::rule("required"), DecodeFailure::MissingOrNull),
            _ => (message, DecodeFailure::TypeMismatch),
        };
        self.state.record(&self.path, &message, kind);
    }

    fn placeholder(self) -> Self {
        let mismatched_ancestor = self
            .mismatched_ancestor
            .or_else(|| (!matches!(self.slot, Slot::Placeholder(_))).then_some(self.input_path.len()));
        Input {
            slot: Slot::Placeholder(0),
            mismatched_ancestor,
            ..self
        }
    }

    /// Record that this placeholder offers the type one of `alternatives` values...
    fn serve(&self, alternatives: usize) {
        *self.state.served.borrow_mut() = Some((self.path.clone(), alternatives));
    }

    fn at<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|failure| failure.at(&self.path))
    }
}

macro_rules! integer {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(attempt) => {
                        self.serve(2);
                        Some(Ok(if attempt == 0 { 0 } else { 1 }))
                    }
                    Slot::Value(InputValue::Number(number)) => {
                        number.as_i128()
                            .map(|number| <$kind>::try_from(number).map_err(|_| ()))
                            .or_else(|| number.as_u128().map(|number| <$kind>::try_from(number).map_err(|_| ())))
                    }
                    Slot::Value(InputValue::String(text)) => match text.trim().parse::<$kind>() {
                        Ok(value) => Some(Ok(value)),
                        Err(error) if matches!(
                            error.kind(),
                            std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                        ) => Some(Err(())),
                        Err(_) => None,
                    }
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = match read {
                    Some(Ok(value)) => value,
                    Some(Err(_)) => {
                        self.mismatch(
                            Message::rule("between")
                                .with("min", <$kind>::MIN.to_string())
                                .with("max", <$kind>::MAX.to_string())
                                .implied_by_type(),
                        );
                        0
                    }
                    None => {
                        self.mismatch(Message::rule("integer").implied_by_type());
                        0
                    }
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

macro_rules! float {
    ($($method:ident => $kind:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                let read = match self.slot {
                    Slot::Placeholder(_) => Some(0.0),
                    Slot::Value(InputValue::Number(number)) => number.as_f64(),
                    Slot::Value(InputValue::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()),
                    Slot::Value(_) | Slot::Object(_) => None,
                };

                let value = read.unwrap_or_else(|| {
                    self.mismatch(Message::rule("numeric").implied_by_type());
                    0.0
                });
                #[allow(clippy::cast_possible_truncation, trivial_numeric_casts, reason = "an `f32` asked for one")]
                let value = value as $kind;
                let value = if value.is_finite() {
                    value
                } else {
                    self.mismatch(Message::rule("finite").implied_by_type());
                    0.0
                };
                self.at(visitor.$visit(value))
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Input<'a, '_> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let value = match self.slot {
            Slot::Value(value) => value,
            Slot::Object(map) => {
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
            Slot::Placeholder(_) => return self.at(visitor.visit_unit()),
        };

        let result = match value {
            InputValue::Null => visitor.visit_unit(),
            InputValue::Bool(value) => visitor.visit_bool(*value),
            InputValue::Number(number) => {
                // Decimal's deserialize_any has no exact-number hint, so keep its text out of the float visitor...
                if is_decimal_output::<V::Value>() {
                    if crate::numeric::validate_decimal_text(number.as_str()).is_err() {
                        Err(Failure::new(Kind::Invalid))
                    } else {
                        visitor.visit_str(number.as_str())
                    }
                } else if let Some(value) = number.as_u64() {
                    visitor.visit_u64(value)
                } else if let Some(value) = number.as_i64() {
                    visitor.visit_i64(value)
                } else if let Some(value) = number.as_f64().filter(|value| value.is_finite()) {
                    visitor.visit_f64(value)
                } else {
                    Err(de::Error::custom("JSON number exceeds the finite numeric range"))
                }
            }
            InputValue::File(_) => {
                self.mismatch(Message::rule("invalid"));
                visitor.visit_borrowed_str("")
            }
            InputValue::String(text) => {
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    Err(Failure::new(Kind::Invalid))
                } else {
                    visitor.visit_borrowed_str(text)
                }
            }
            InputValue::Array(items) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                return self.at(visitor.visit_seq(Items::new(&self, items)));
            }
            InputValue::Object(map) => {
                let last_key = Cell::new(None);
                return self.at(visitor.visit_map(Fields::new(&self, map, &[], &last_key)));
            }
        };
        self.at(result)
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let read = match self.slot {
            Slot::Placeholder(_) => Some(false),
            Slot::Value(value) => super::presence::parse_bool(value),
            Slot::Object(_) => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("boolean").implied_by_type());
            false
        });
        self.at(visitor.visit_bool(value))
    }

    integer! {
        deserialize_i8 => i8, visit_i8;
        deserialize_i16 => i16, visit_i16;
        deserialize_i32 => i32, visit_i32;
        deserialize_i64 => i64, visit_i64;
        deserialize_i128 => i128, visit_i128;
        deserialize_u8 => u8, visit_u8;
        deserialize_u16 => u16, visit_u16;
        deserialize_u32 => u32, visit_u32;
        deserialize_u64 => u64, visit_u64;
        deserialize_u128 => u128, visit_u128;
    }

    float! {
        deserialize_f32 => f32, visit_f32;
        deserialize_f64 => f64, visit_f64;
    }

    fn deserialize_char<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        let mut chars = match self.slot {
            Slot::Value(InputValue::String(text)) => Some(text.chars()),
            _ => None,
        };
        let read = match chars.as_mut().map(|chars| (chars.next(), chars.next())) {
            Some((Some(char), None)) => Some(char),
            _ if matches!(self.slot, Slot::Placeholder(_)) => Some(' '),
            _ => None,
        };

        let value = read.unwrap_or_else(|| {
            self.mismatch(Message::rule("character").implied_by_type());
            ' '
        });
        self.at(visitor.visit_char(value))
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => {
                if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(text).is_err() {
                    return Err(Failure::new(Kind::Invalid).at(&self.path));
                }
                self.at(visitor.visit_borrowed_str(text))
            }
            Slot::Placeholder(attempt) => {
                self.serve(PLACEHOLDER_TEXT.len());
                self.at(visitor.visit_borrowed_str(PLACEHOLDER_TEXT[attempt.min(PLACEHOLDER_TEXT.len() - 1)]))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("string").implied_by_type());
                self.at(visitor.visit_borrowed_str(""))
            }
        }
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::String(text)) => self.at(visitor.visit_borrowed_bytes(text.as_bytes())),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_password_target::<V::Value>() {
            if let Some(ancestor) = self.mismatched_ancestor {
                self.state.record_password(&self.input_path[..ancestor]);
            } else {
                self.state.record_password(&self.input_path);
            }
        }
        if is_ulid_target::<V::Value>() {
            check_ulid_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        if is_decimal_target::<V::Value>() {
            check_decimal_slot(self.slot).map_err(|failure| failure.at(&self.path))?;
        }
        match self.slot {
            Slot::Value(InputValue::Null) | Slot::Placeholder(_) => self.at(visitor.visit_none()),
            Slot::Value(_) | Slot::Object(_) => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if !matches!(self.slot, Slot::Value(InputValue::Null) | Slot::Placeholder(_)) {
            self.mismatch(Message::rule("invalid"));
        }
        self.at(visitor.visit_unit())
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        if name == crate::http::upload::UPLOADED_FILE_NEWTYPE {
            return match self.slot {
                Slot::Value(InputValue::File(file)) => self
                    .at(crate::http::upload::with_decoding_file(file.clone(), || {
                        visitor.visit_unit()
                    })),
                Slot::Value(InputValue::Null) => Err(Failure::new(Kind::Required).at(&self.path)),
                _ => Err(Failure::new(Kind::Invalid).at(&self.path)),
            };
        }
        if name == crate::hash::PASSWORD_NEWTYPE {
            if let Some(ancestor) = self.mismatched_ancestor {
                self.state.record_password(&self.input_path[..ancestor]);
            } else {
                self.state.record_password(&self.input_path);
            }
            if let Slot::Value(InputValue::String(text)) = self.slot
                && text.len() > crate::hash::MAX_PASSWORD_BYTES
            {
                self.mismatch(Message::rule("max_bytes").with("max", crate::hash::MAX_PASSWORD_BYTES.to_string()));
            }
            return visitor.visit_newtype_struct(self);
        }
        if name == "$serde_json::private::RawValue" {
            let raw = match self.slot {
                Slot::Placeholder(_) => "null".to_owned(),
                Slot::Value(value) => crate::http::input::to_raw_json_string(value)
                    .ok_or_else(|| Failure::new(Kind::Invalid).at(&self.path))?,
                Slot::Object(map) => crate::http::input::object_to_raw_json_string(map)
                    .ok_or_else(|| Failure::new(Kind::Invalid).at(&self.path))?,
            };
            return self.at(visitor.visit_map(RawValueEntry(Some(raw))));
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Array(items)) => {
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                // Form fields may number entries in any order, so a list follows their indices...
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Items::new(&self, std::iter::empty()))),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Items::new(&placeholder, std::iter::empty())))
            }
        }
    }

    fn deserialize_tuple<V: Visitor<'a>>(self, len: usize, visitor: V) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Placeholder(_) => self.at(visitor.visit_seq(Placeholders::new(&self, len))),
            Slot::Value(InputValue::Array(items)) => {
                if items.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let items = items.iter().enumerate().map(|(index, item)| (index.to_string(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(InputValue::Object(map)) | Slot::Object(map)
                if map.keys().all(|key| super::is_list_index(key)) =>
            {
                if map.len() > len {
                    self.mismatch(Message::rule("invalid"));
                }
                let mut items: Vec<_> = map.iter().collect();
                items.sort_by_key(|(key, _)| key.parse::<usize>().unwrap_or(usize::MAX));
                let items = items.into_iter().map(|(key, item)| (key.clone(), item));
                self.at(visitor.visit_seq(Items::new(&self, items)))
            }
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                placeholder.at(visitor.visit_seq(Placeholders::new(&placeholder, len)))
            }
        }
    }

    fn deserialize_tuple_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Failure> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_struct("", &[], visitor)
    }

    fn deserialize_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        match self.slot {
            Slot::Value(InputValue::Object(map)) | Slot::Object(map) => {
                let last_key = Cell::new(None);
                match visitor.visit_map(Fields::new(&self, map, fields, &last_key)) {
                    Ok(value) => Ok(value),
                    Err(failure) if matches!(failure.kind, Kind::Duplicate) => {
                        let path = match last_key.get() {
                            Some(key) => path_of(&self, key),
                            None => self.path.clone(),
                        };
                        Err(failure.at(&path))
                    }
                    Err(failure) => Err(failure.at(&self.path)),
                }
            }
            Slot::Placeholder(_) => {
                let last_key = Cell::new(None);
                self.at(visitor.visit_map(Fields::placeholder(&self, fields, &last_key)))
            }
            Slot::Value(_) => {
                self.mismatch(Message::rule("array").implied_by_type());
                let placeholder = self.placeholder();
                let last_key = Cell::new(None);
                placeholder.at(visitor.visit_map(Fields::placeholder(&placeholder, fields, &last_key)))
            }
        }
    }

    fn deserialize_enum<V: Visitor<'a>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Failure> {
        // Input fields hold only fieldless enums, which `Enum` derives, so a variant is its name...
        let variant = match self.slot {
            Slot::Value(InputValue::String(variant)) => variant.as_str(),
            Slot::Placeholder(_) => variants.first().copied().unwrap_or_default(),
            Slot::Value(_) | Slot::Object(_) => {
                self.mismatch(Message::rule("invalid"));
                variants.first().copied().unwrap_or_default()
            }
        };
        self.at(visitor.visit_enum(Variant(variant)))
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        self.at(visitor.visit_unit())
    }
}

struct Items<'p, 'a, 's, I> {
    parent: &'p Input<'a, 's>,
    items: I,
}

impl<'p, 'a, 's, I> Items<'p, 'a, 's, I> {
    const fn new(parent: &'p Input<'a, 's>, items: I) -> Self {
        Self { parent, items }
    }
}

impl<'a, I: Iterator<Item = (String, &'a InputValue)>> de::SeqAccess<'a> for Items<'_, 'a, '_, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        loop {
            let Some((index, item)) = self.items.next() else {
                return Ok(None);
            };

            let child = self.parent.child(&index, Slot::Value(item));
            let child = match self.parent.state.failed(&child.path) {
                Some(failed) => {
                    self.parent.state.record(&child.path, &failed.message, failed.kind);
                    if failed.skip {
                        continue;
                    }
                    Input {
                        slot: Slot::Placeholder(failed.attempt),
                        ..child
                    }
                }
                None => child,
            };
            let path = child.path.clone();
            if is_ulid_target::<T>() {
                check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            if is_decimal_target::<T>() {
                check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
            }
            return seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path));
        }
    }
}

struct Placeholders<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    index: usize,
    len: usize,
}

impl<'p, 'a, 's> Placeholders<'p, 'a, 's> {
    const fn new(parent: &'p Input<'a, 's>, len: usize) -> Self {
        Self { parent, index: 0, len }
    }
}

impl<'a> de::SeqAccess<'a> for Placeholders<'_, 'a, '_> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'a>>(&mut self, seed: T) -> Result<Option<T::Value>, Failure> {
        if self.index == self.len {
            return Ok(None);
        }
        self.index += 1;
        let child = self.parent.child((self.index - 1).to_string(), Slot::Placeholder(0));
        let path = child.path.clone();
        seed.deserialize(child).map(Some).map_err(|failure| failure.at(&path))
    }
}

/// A map's entries, found one at a time as the visitor asks for them, so a reading that fails
/// early doesn't walk the rest of a large map. Declared fields come first, then the map's others...
struct Fields<'p, 'a, 's> {
    parent: &'p Input<'a, 's>,
    fields: &'static [&'static str],
    declared: std::slice::Iter<'static, &'static str>,
    source: Source<'a>,
    value: Option<(&'a str, Slot<'a>)>,
    last_key: &'p Cell<Option<&'a str>>,
}

/// What a [`Fields`] reads: a map, with its entries still to read, or a placeholder, which offers
/// only the declared fields...
enum Source<'a> {
    Map(&'a InputObject, indexmap::map::Iter<'a, String, InputValue>),
    Placeholder,
}

impl<'p, 'a, 's> Fields<'p, 'a, 's> {
    fn new(
        parent: &'p Input<'a, 's>,
        map: &'a InputObject,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Map(map, map.iter()),
            value: None,
            last_key,
        }
    }

    fn placeholder(
        parent: &'p Input<'a, 's>,
        fields: &'static [&'static str],
        last_key: &'p Cell<Option<&'a str>>,
    ) -> Self {
        Self {
            parent,
            fields,
            declared: fields.iter(),
            source: Source::Placeholder,
            value: None,
            last_key,
        }
    }

    /// The next entry, with `None` for a value left out of this reading.
    fn next_entry(&mut self) -> Option<(&'a str, Option<Slot<'a>>)> {
        loop {
            let (key, slot) = match (self.declared.next(), &mut self.source) {
                (Some(&field), Source::Map(map, _)) => (field, map.get(field).map(Slot::Value)),
                (Some(&field), Source::Placeholder) => (field, Some(Slot::Placeholder(0))),
                (None, Source::Map(_, others)) => {
                    let fields = self.fields;
                    let (key, value) = others.find(|(key, _)| !fields.contains(&key.as_str()))?;
                    (key.as_str(), Some(Slot::Value(value)))
                }
                (None, Source::Placeholder) => return None,
            };

            match (self.parent.state.failed(&path_of(self.parent, key)), slot) {
                (Some(failed), _) if failed.skip => return Some((key, None)),
                (Some(failed), _) => return Some((key, Some(Slot::Placeholder(failed.attempt)))),
                (None, Some(slot)) => return Some((key, Some(slot))),
                (None, None) => {}
            }
        }
    }
}

fn path_of(parent: &Input<'_, '_>, field: &str) -> Vec<String> {
    let mut path = parent.path.clone();
    path.push(field.to_owned());
    path
}

impl<'a> de::MapAccess<'a> for Fields<'_, 'a, '_> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        let (key, slot) = loop {
            match self.next_entry() {
                None => return Ok(None),
                Some((key, Some(slot))) => break (key, slot),
                Some((key, None)) => {
                    let path = path_of(self.parent, key);
                    if let Some(failed) = self.parent.state.failed(&path)
                        && !matches!(self.parent.slot, Slot::Placeholder(_))
                    {
                        self.parent.state.record(&path, &failed.message, failed.kind);
                    }
                }
            }
        };
        self.last_key.set(Some(key));
        self.value = Some((key, slot));

        if is_ulid_target::<K>() && !super::text::ulid(key) {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }
        if is_decimal_target::<K>() && crate::numeric::validate_decimal_text(key).is_err() {
            return Err(Failure::new(Kind::Invalid).at(&path_of(self.parent, key)));
        }

        seed.deserialize(Key(key))
            .map(Some)
            .map_err(|failure| match failure.kind {
                Kind::Unknown(_) => failure.at(&self.parent.path),
                _ => failure.at(&path_of(self.parent, key)),
            })
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let (key, slot) = self.value.take().expect("a key before its value");
        let child = self.parent.child(key, slot);

        // Serde reported this field missing on an earlier reading, and a left-out `Sometimes` field is `Missing`...
        if matches!(self.source, Source::Map(map, _) if !map.contains_key(key)) && is_sometimes::<V::Value>() {
            return seed.deserialize(LeftOut).map_err(|failure| failure.at(&child.path));
        }

        if let Some(failed) = self.parent.state.failed(&child.path)
            && !matches!(self.parent.slot, Slot::Placeholder(_))
        {
            self.parent.state.record(&child.path, &failed.message, failed.kind);
        }
        let path = child.path.clone();
        if is_ulid_target::<V>() {
            check_ulid_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        if is_decimal_target::<V>() {
            check_decimal_slot(child.slot).map_err(|failure| failure.at(&path))?;
        }
        seed.deserialize(child).map_err(|failure| failure.at(&path))
    }
}

fn is_sometimes<T>() -> bool {
    let sometimes = std::any::type_name::<Sometimes<()>>();
    let generic = sometimes.strip_suffix("()>").expect("a generic type name");
    std::any::type_name::<T>().starts_with(generic)
}

/// The input of a [`Sometimes`] field that the input leaves out, which decodes as `Missing`.
struct LeftOut;

impl<'a> de::Deserializer<'a> for LeftOut {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
        unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

struct Key<'a>(&'a str);

/// Whether `key` is a canonical base-10 integer spelling (no leading `+`, no `-0`, no leading zeros).
fn is_canonical_integer_key(key: &str, signed: bool) -> bool {
    let digits = match key.as_bytes() {
        [b'-', rest @ ..] if signed => {
            if !matches!(rest, [b'1'..=b'9', ..]) {
                return false;
            }
            rest
        }
        bytes => bytes,
    };
    match digits {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit),
        _ => false,
    }
}

macro_rules! key_integer {
    ($($method:ident => $kind:ty, $visit:ident, $signed:expr;)*) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
                if !is_canonical_integer_key(self.0, $signed) {
                    return Err(Failure::new(Kind::Invalid));
                }
                match self.0.parse::<$kind>() {
                    Ok(value) => visitor.$visit(value),
                    Err(_) => Err(Failure::new(Kind::Invalid)),
                }
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for Key<'a> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Failure> {
        if is_decimal_output::<V::Value>() && crate::numeric::validate_decimal_text(self.0).is_err() {
            return Err(Failure::new(Kind::Invalid));
        }
        visitor.visit_borrowed_str(self.0)
    }

    key_integer! {
        deserialize_i8 => i8, visit_i8, true;
        deserialize_i16 => i16, visit_i16, true;
        deserialize_i32 => i32, visit_i32, true;
        deserialize_i64 => i64, visit_i64, true;
        deserialize_i128 => i128, visit_i128, true;
        deserialize_u8 => u8, visit_u8, false;
        deserialize_u16 => u16, visit_u16, false;
        deserialize_u32 => u32, visit_u32, false;
        deserialize_u64 => u64, visit_u64, false;
        deserialize_u128 => u128, visit_u128, false;
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(self, _name: &'static str, visitor: V) -> Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        <W: Visitor<'a>>
        bool f32 f64 char str string bytes byte_buf option unit unit_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct RawValueEntry(Option<String>);

impl<'a> de::MapAccess<'a> for RawValueEntry {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'a>>(&mut self, seed: K) -> Result<Option<K::Value>, Failure> {
        if self.0.is_some() {
            seed.deserialize(de::value::StrDeserializer::<Failure>::new(
                "$serde_json::private::RawValue",
            ))
            .map(Some)
        } else {
            Ok(None)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'a>>(&mut self, seed: V) -> Result<V::Value, Failure> {
        let raw = self.0.take().expect("next_value_seed called after next_key_seed");
        seed.deserialize(de::value::StringDeserializer::<Failure>::new(raw))
    }
}

struct Variant<'a>(&'a str);

impl<'a> de::EnumAccess<'a> for Variant<'a> {
    type Error = Failure;
    type Variant = UnitVariant;

    fn variant_seed<V: DeserializeSeed<'a>>(self, seed: V) -> Result<(V::Value, UnitVariant), Failure> {
        let variant = seed.deserialize(de::value::StrDeserializer::<Failure>::new(self.0))?;
        Ok((variant, UnitVariant))
    }
}

struct UnitVariant;

impl<'a> de::VariantAccess<'a> for UnitVariant {
    type Error = Failure;

    fn unit_variant(self) -> Result<(), Failure> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'a>>(self, _: T) -> Result<T::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn tuple_variant<V: Visitor<'a>>(self, _: usize, _: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }

    fn struct_variant<V: Visitor<'a>>(self, _: &'static [&'static str], _: V) -> Result<V::Value, Failure> {
        Err(Failure::new(Kind::Invalid))
    }
}

#[derive(Debug)]
pub struct Failure {
    path: Option<Vec<String>>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Missing(&'static str),
    Required,
    Unknown(String),
    Selected,
    Duplicate,
    Invalid,
}

impl Failure {
    const fn new(kind: Kind) -> Self {
        Self { path: None, kind }
    }

    fn at(mut self, path: &[String]) -> Self {
        self.path.get_or_insert_with(|| path.to_vec());
        self
    }

    fn resolve(self) -> (Vec<String>, Message, DecodeFailure) {
        let mut path = self.path.unwrap_or_default();

        let (message, kind) = match self.kind {
            Kind::Missing(field) => {
                path.push(field.to_owned());
                (Message::rule("required"), DecodeFailure::MissingOrNull)
            }
            Kind::Required => (Message::rule("required"), DecodeFailure::MissingOrNull),
            Kind::Unknown(field) => {
                path.push(field);
                (Message::rule("prohibited"), DecodeFailure::TypeMismatch)
            }
            Kind::Selected => (Message::rule("selected").implied_by_type(), DecodeFailure::TypeMismatch),
            Kind::Duplicate | Kind::Invalid => (Message::rule("invalid"), DecodeFailure::TypeMismatch),
        };

        (path, message, kind)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::Missing(field) => write!(f, "missing field `{field}`"),
            Kind::Required => f.write_str("required value"),
            Kind::Unknown(field) => write!(f, "unknown field `{field}`"),
            Kind::Selected => f.write_str("unknown variant"),
            Kind::Duplicate | Kind::Invalid => f.write_str("invalid value"),
        }
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    // Hide type-provided messages that may expose submitted values or developer-only details...
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::new(Kind::Invalid)
    }

    fn invalid_type(_: de::Unexpected<'_>, _: &dyn de::Expected) -> Self {
        Self::new(Kind::Invalid)
    }

    fn missing_field(field: &'static str) -> Self {
        Self::new(Kind::Missing(field))
    }

    fn duplicate_field(_field: &'static str) -> Self {
        Self::new(Kind::Duplicate)
    }

    fn unknown_field(field: &str, _expected: &'static [&'static str]) -> Self {
        Self::new(Kind::Unknown(field.to_owned()))
    }

    fn unknown_variant(_: &str, _: &'static [&'static str]) -> Self {
        Self::new(Kind::Selected)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::*;

    fn read<T: DeserializeOwned>(input: &Value) -> Result<T, InvalidInput> {
        let input = crate::http::input::from_json_map(input.as_object().unwrap().clone());
        deserialize_input(&input)
    }

    fn errors(invalid: &InvalidInput) -> Vec<(&str, &str)> {
        invalid
            .errors()
            .iter()
            .flat_map(|(field, messages)| messages.iter().map(move |message| (field.as_str(), message.as_str())))
            .collect()
    }

    #[derive(Debug, Deserialize)]
    #[expect(dead_code, reason = "only deserialized")]
    struct NewUser {
        name: String,
        age: u8,
    }

    #[test]
    fn values_out_of_the_types_range_say_so() {
        let invalid = read::<NewUser>(&json!({ "name": "Taylor", "age": "300" })).unwrap_err();

        assert_eq!(errors(&invalid), [("age", "The age field must be between 0 and 255.")]);
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Status {
        Active,
        Archived,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(dead_code, reason = "only deserialized")]
    struct Filter {
        status: Status,
        page: u32,
    }

    #[test]
    fn variants_and_unknown_fields_have_laravels_messages() {
        let invalid = read::<Filter>(&json!({ "status": "deleted", "page": "2", "admin": "1" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("status", "The selected status is invalid."),
                ("admin", "The admin field is prohibited."),
            ]
        );
    }

    #[test]
    fn reading_large_input_again_is_bounded() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Line {
            sku: String,
            quantity: u32,
        }

        let lines = (0..10_000).map(|_| json!({ "sku": "A", "quantity": 1 }));
        let lines: Vec<InputValue> = lines.chain((0..10).map(|_| json!({}))).map(InputValue::from).collect();

        let invalid = deserialize::<Vec<Line>>(&InputValue::Array(lines)).unwrap_err();

        let errors = errors(&invalid);
        assert_eq!(errors[0], ("10000.sku", "The 10000.sku field is required."));
        assert!(errors.len() < 20, "only some missing fields are read again: {errors:?}");
    }

    #[test]
    fn a_value_that_fails_its_type_doesnt_hide_later_missing_fields() {
        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only deserialized")]
        struct Event {
            starts_on: crate::time::civil::Date,
            address: std::net::IpAddr,
            seats: NonZeroU32,
            title: String,
            remember: bool,
        }

        let invalid =
            read::<Event>(&json!({ "starts_on": "2024-13-01", "address": "nowhere", "seats": "0" })).unwrap_err();

        assert_eq!(
            errors(&invalid),
            [
                ("starts_on", "The starts on field is invalid."),
                ("address", "The address field is invalid."),
                ("seats", "The seats field is invalid."),
                ("title", "The title field is required."),
                ("remember", "The remember field is required."),
            ]
        );
    }

    #[derive(Debug, Deserialize)]
    struct OrderLine {
        #[expect(dead_code, reason = "only decoding is under test")]
        name: String,
    }

    #[derive(Debug, Deserialize)]
    struct BigOrder {
        #[expect(dead_code, reason = "only decoding is under test")]
        items: Vec<OrderLine>,
    }

    #[test]
    fn input_the_type_never_reaches_doesnt_cost_a_reading_each() {
        let mut input = InputObject::new();
        input.insert(
            "items".to_owned(),
            InputValue::Array(vec![InputValue::from(json!({})); MAX_READINGS]),
        );
        input.extend((0..100_000).map(|key| (key.to_string(), InputValue::from(json!(0)))));

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let invalid = deserialize_input::<BigOrder>(&input).unwrap_err();
            let _ = done.send(invalid.errors().len());
        });

        let errors = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("each reading reads only the input it reaches");
        assert_eq!(errors, MAX_READINGS);
    }

    #[test]
    fn ulid_target_detects_wrapped_ulids() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        assert!(is_ulid_target::<ulid::Ulid>());
        assert!(is_ulid_target::<PhantomData<ulid::Ulid>>());
        assert!(is_ulid_target::<Option<ulid::Ulid>>());
        assert!(is_ulid_target::<Box<ulid::Ulid>>());
        assert!(is_ulid_target::<Arc<ulid::Ulid>>());
        assert!(is_ulid_target::<Rc<ulid::Ulid>>());
        assert!(is_ulid_target::<Cell<ulid::Ulid>>());
        assert!(is_ulid_target::<RefCell<ulid::Ulid>>());
        assert!(is_ulid_target::<Mutex<ulid::Ulid>>());
        assert!(is_ulid_target::<RwLock<ulid::Ulid>>());
        assert!(is_ulid_target::<Cow<'static, ulid::Ulid>>());
        assert!(is_ulid_target::<Sometimes<ulid::Ulid>>());
        assert!(is_ulid_target::<PhantomData<Option<Box<ulid::Ulid>>>>());
        assert!(is_ulid_target::<PhantomData<Box<ulid::Ulid>>>());
        assert!(!is_ulid_target::<String>());
        assert!(!is_ulid_target::<Option<String>>());
    }

    #[test]
    fn decimal_target_detects_wrapped_decimals() {
        use std::borrow::Cow;
        use std::marker::PhantomData;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex, RwLock};

        use crate::numeric::Decimal;

        assert!(is_decimal_target::<Decimal>());
        assert!(is_decimal_target::<PhantomData<Decimal>>());
        assert!(is_decimal_target::<Option<Decimal>>());
        assert!(is_decimal_target::<Box<Decimal>>());
        assert!(is_decimal_target::<Arc<Decimal>>());
        assert!(is_decimal_target::<Rc<Decimal>>());
        assert!(is_decimal_target::<Cell<Decimal>>());
        assert!(is_decimal_target::<RefCell<Decimal>>());
        assert!(is_decimal_target::<Mutex<Decimal>>());
        assert!(is_decimal_target::<RwLock<Decimal>>());
        assert!(is_decimal_target::<Cow<'static, Decimal>>());
        assert!(is_decimal_target::<Sometimes<Decimal>>());
        assert!(is_decimal_target::<PhantomData<Option<Box<Decimal>>>>());
        assert!(!is_decimal_target::<String>());
        assert!(!is_decimal_target::<Option<String>>());
    }

    #[test]
    fn decimal_index_set_and_index_map_reject_extreme_exponents_without_aborting() {
        use indexmap::{IndexMap, IndexSet};

        use crate::numeric::Decimal;

        #[derive(Debug, Deserialize)]
        #[expect(dead_code, reason = "only decoding is under test")]
        struct IndexedDecimals {
            set: IndexSet<Decimal>,
            map: IndexMap<Decimal, String>,
        }

        let raw: &serde_json::value::RawValue = serde_json::from_str(
            r#"{"set":["1e9223372036854775807",1e9223372036854775807],"map":{"1e9223372036854775807":"x"}}"#,
        )
        .unwrap();
        let payload = crate::http::input::from_raw_json(raw).unwrap();
        let invalid = deserialize::<IndexedDecimals>(&payload).unwrap_err();
        let fields: Vec<&str> = invalid.errors().keys().map(String::as_str).collect();
        assert_eq!(fields, ["set.0", "set.1", "map.1e9223372036854775807"]);
    }
}
