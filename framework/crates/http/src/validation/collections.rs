use std::borrow::Cow;
use std::collections::HashSet;

use super::Field;
use super::decoded::{Decoded, raw_strict_eq};
use super::messages::{Message, display_value};
use crate::http::input::InputValue;

pub(super) fn min_items(field: &Field<'_>, min: usize) -> Option<Message> {
    decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len < min).then(|| Message::rule("min_items").with("min", min.to_string())),
    )
}

pub(super) fn max_items(field: &Field<'_>, max: usize) -> Option<Message> {
    raw_or_decoded_item_count(field).map_or_else(
        || Some(Message::rule("array").implied_by_type()),
        |len| (len > max).then(|| Message::rule("max_items").with("max", max.to_string())),
    )
}

pub(super) fn list(field: &Field<'_>) -> Option<Message> {
    let valid = match field.value {
        Some(value) => is_list(Some(value)),
        None => matches!(field.decoded, Decoded::List(_)),
    };
    (!valid).then(|| Message::rule("list"))
}

pub(super) fn allowed_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    let failure = |unexpected: &[&str]| {
        Message::rule("allowed_keys")
            .with("values", keys.join(", "))
            .with("unexpected", unexpected.join(", "))
    };
    let Some(submitted) = collection_keys(field) else {
        return Some(failure(&[]));
    };
    let unexpected: Vec<_> = submitted
        .iter()
        .map(AsRef::as_ref)
        .filter(|key| !keys.iter().any(|allowed| allowed == key))
        .collect();
    (!unexpected.is_empty()).then(|| failure(&unexpected))
}

pub(super) fn required_keys(field: &Field<'_>, keys: &[String]) -> Option<Message> {
    collection_keys(field)
        .is_none_or(|submitted| {
            !keys
                .iter()
                .all(|key| submitted.iter().any(|actual| key == actual.as_ref()))
        })
        .then(|| Message::rule("required_keys").with("values", keys.join(", ")))
}

pub(super) fn contains(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let holds_all = is_collection(field.decoded) && values.iter().all(|expected| holds(field.decoded, expected));
    (!holds_all).then(|| Message::rule("contains"))
}

pub(super) fn doesnt_contain(field: &Field<'_>, values: &[InputValue]) -> Option<Message> {
    let holds_any = !is_collection(field.decoded) || values.iter().any(|expected| holds(field.decoded, expected));
    holds_any.then(|| {
        Message::rule("doesnt_contain").with(
            "values",
            values.iter().map(display_value).collect::<Vec<_>>().join(", "),
        )
    })
}

fn is_collection(decoded: &Decoded<'_>) -> bool {
    matches!(
        decoded,
        Decoded::List(_)
            | Decoded::Set(_)
            | Decoded::Map(_)
            | Decoded::Raw(InputValue::Array(_) | InputValue::Object(_))
            | Decoded::Json(serde_json::Value::Array(_) | serde_json::Value::Object(_))
    )
}

/// Whether a collection field holds a member equal to `expected`.
fn holds(decoded: &Decoded<'_>, expected: &InputValue) -> bool {
    let json_eq = |item: &serde_json::Value| raw_strict_eq(&InputValue::from(item.clone()), expected);
    match decoded {
        Decoded::List(items) => items.iter().any(|item| item.matches_member(expected)),
        Decoded::Set(set) => set.items.iter().any(|item| item.matches_member(expected)),
        Decoded::Map(map) => map.entries.iter().any(|(_, _, item)| item.matches_member(expected)),
        Decoded::Raw(InputValue::Array(items)) => items.iter().any(|item| raw_strict_eq(item, expected)),
        Decoded::Raw(InputValue::Object(map)) => map.values().any(|item| raw_strict_eq(item, expected)),
        Decoded::Json(serde_json::Value::Array(items)) => items.iter().any(json_eq),
        Decoded::Json(serde_json::Value::Object(map)) => map.values().any(json_eq),
        _ => false,
    }
}

pub(super) fn distinct(field: &Field<'_>) -> Option<Message> {
    match field.decoded {
        Decoded::Set(set) => {
            let submitted = raw_item_count(field.value).unwrap_or(set.len);
            (set.len < submitted).then(|| Message::rule("distinct"))
        }
        Decoded::List(items) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(item))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Map(map) => {
            let mut seen = HashSet::with_capacity(map.entries.len());
            map.entries
                .iter()
                .any(|(_, _, value)| !seen.insert(value))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Raw(InputValue::Array(items)) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(Decoded::Raw(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Raw(InputValue::Object(map)) => {
            let mut seen = HashSet::with_capacity(map.len());
            map.values()
                .any(|item| !seen.insert(Decoded::Raw(item)))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Json(serde_json::Value::Array(items)) => {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .any(|item| !seen.insert(Decoded::Json(item.clone())))
                .then(|| Message::rule("distinct"))
        }
        Decoded::Json(serde_json::Value::Object(map)) => {
            let mut seen = HashSet::with_capacity(map.len());
            map.values()
                .any(|item| !seen.insert(Decoded::Json(item.clone())))
                .then(|| Message::rule("distinct"))
        }
        _ => Some(Message::rule("array")),
    }
}

fn is_list(value: Option<&InputValue>) -> bool {
    match value {
        Some(InputValue::Array(_)) => true,
        Some(InputValue::Object(items)) => items.keys().enumerate().all(|(index, key)| *key == index.to_string()),
        _ => false,
    }
}

fn raw_item_count(value: Option<&InputValue>) -> Option<usize> {
    match value {
        Some(InputValue::Array(items)) => Some(items.len()),
        Some(InputValue::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn decoded_item_count(field: &Field<'_>) -> Option<usize> {
    match field.decoded {
        Decoded::List(items) => Some(items.len()),
        Decoded::Set(set) => Some(set.len),
        Decoded::Map(map) => Some(map.len),
        Decoded::Raw(InputValue::Array(items)) => Some(items.len()),
        Decoded::Raw(InputValue::Object(items)) => Some(items.len()),
        Decoded::Json(serde_json::Value::Array(items)) => Some(items.len()),
        Decoded::Json(serde_json::Value::Object(items)) => Some(items.len()),
        _ => None,
    }
}

fn raw_or_decoded_item_count(field: &Field<'_>) -> Option<usize> {
    if field.value.is_some() {
        raw_item_count(field.value)
    } else {
        decoded_item_count(field)
    }
}

fn collection_keys<'a>(field: &'a Field<'a>) -> Option<Vec<Cow<'a, str>>> {
    if let Some(value) = field.value {
        return match value {
            InputValue::Array(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
            InputValue::Object(items) => Some(items.keys().map(|key| Cow::Borrowed(key.as_str())).collect()),
            _ => None,
        };
    }
    match field.decoded {
        Decoded::List(items) => Some((0..items.len()).map(|index| Cow::Owned(index.to_string())).collect()),
        Decoded::Set(set) => Some((0..set.len).map(|index| Cow::Owned(index.to_string())).collect()),
        Decoded::Map(map) => Some(map.entries.iter().map(|(k, _, _)| Cow::Borrowed(k.as_str())).collect()),
        _ => None,
    }
}
