//! TOML as plain values in file order, and the strict table reads the
//! manifests use: an unknown or a missing key is an error that names it.

use std::fmt;

use crate::Error;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Array(Vec<Value>),
    Table(Table),
    Other,
}

pub(crate) type Table = Vec<(String, Value)>;

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(value) => write!(f, "{value}"),
            Value::Float(value) => write!(f, "{value}"),
            Value::Str(value) => write!(f, "{value:?}"),
            Value::Bool(value) => write!(f, "{value}"),
            Value::Array(_) => f.write_str("an array"),
            Value::Table(_) => f.write_str("a table"),
            Value::Other => f.write_str("a value"),
        }
    }
}

pub(crate) fn parse_document(text: &str) -> Result<Table, Error> {
    let document: toml_edit::DocumentMut =
        text.parse().map_err(|error| Error(format!("{error}")))?;
    Ok(table_of(document.as_table()))
}

fn table_of(table: &toml_edit::Table) -> Table {
    table
        .iter()
        .map(|(key, item)| (key.to_owned(), item_value(item)))
        .collect()
}

fn item_value(item: &toml_edit::Item) -> Value {
    match item {
        toml_edit::Item::Value(value) => plain(value),
        toml_edit::Item::Table(table) => Value::Table(table_of(table)),
        toml_edit::Item::ArrayOfTables(tables) => {
            Value::Array(tables.iter().map(|t| Value::Table(table_of(t))).collect())
        }
        toml_edit::Item::None => Value::Other,
    }
}

fn plain(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(s) => Value::Str(s.value().clone()),
        toml_edit::Value::Integer(i) => Value::Int(*i.value()),
        toml_edit::Value::Float(x) => Value::Float(*x.value()),
        toml_edit::Value::Boolean(b) => Value::Bool(*b.value()),
        toml_edit::Value::Datetime(_) => Value::Other,
        toml_edit::Value::Array(array) => Value::Array(array.iter().map(plain).collect()),
        toml_edit::Value::InlineTable(table) => Value::Table(
            table
                .iter()
                .map(|(key, value)| (key.to_owned(), plain(value)))
                .collect(),
        ),
    }
}

/// `value` as a table holding every one of `keys`, and of `optional` at most.
pub(crate) fn table<'a>(
    value: &'a Value,
    place: &str,
    keys: &[&str],
    optional: &[&str],
) -> Result<&'a Table, Error> {
    let Value::Table(table) = value else {
        refuse!("{place} must be a table");
    };
    let mut unknown: Vec<&str> = table
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| !keys.contains(key) && !optional.contains(key))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        refuse!("{place} has unknown keys: {}", unknown.join(", "));
    }
    let mut missing: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|key| get(table, key).is_none())
        .collect();
    if !missing.is_empty() {
        missing.sort_unstable();
        refuse!("{place} is missing: {}", missing.join(", "));
    }
    Ok(table)
}

pub(crate) fn get<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    table
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

/// A key [`table`] already proved present.
pub(crate) fn field<'a>(table: &'a Table, key: &str) -> &'a Value {
    get(table, key).expect("table() checked the key")
}

pub(crate) fn string(value: &Value, place: &str) -> Result<String, Error> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        other => refuse!("{place} {other} must be a string"),
    }
}

pub(crate) fn uint(value: &Value, place: &str) -> Result<u64, Error> {
    match value {
        Value::Int(number) if *number >= 0 => Ok(*number as u64),
        other => refuse!("{place} {other} must be a non-negative integer"),
    }
}

pub(crate) fn array<'a>(value: &'a Value, place: &str) -> Result<&'a [Value], Error> {
    match value {
        Value::Array(items) => Ok(items),
        _ => refuse!("{place} must be an array"),
    }
}
