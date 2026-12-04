//! Compact TypeScript-style type strings: the one schema notation RimZ accepts for
//! workflow `meta.args`, agent `schema`, and `rimz agents --schema`.

use std::collections::HashSet;
use std::fmt;

use schemars::JsonSchema;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// Refusal emitted when a JSON object value is supplied where a type string is expected.
const JSON_SCHEMA_REFUSAL: &str = "JSON Schema is no longer accepted; write a type string such as \
                                   `{ verdict: 'pass' | 'fail' }`";

/// Refusal emitted when text parses as a non-empty JSON object, which is rejected as JSON Schema.
const JSON_OBJECT_TEXT_REFUSAL: &str = "JSON Schema is no longer accepted; write a type string \
                                        such as `{ verdict: 'pass' | 'fail' }` (text that parses \
                                        as a JSON object reads as JSON Schema; use unquoted keys \
                                        such as `{ kind: 'ping' }` for an object type of literals)";

/// Bounds recursive nesting across `(…)`, `{…}`, and `[]` so hostile inputs cannot overflow
/// the parser or checker stack.
const MAX_DEPTH: usize = 64;

/// A parsed type string that preserves the author's verbatim source text.
#[derive(Clone, Debug)]
pub struct Schema {
    raw: String,
    ty: Type,
}

impl PartialEq for Schema {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for Schema {}

#[derive(Clone, Debug)]
enum Type {
    String,
    Number,
    Integer,
    Boolean,
    Null,
    Any,
    AnyObject,
    StringLit(String),
    NumberLit { value: Number, raw: String },
    BoolLit(bool),
    Array(Box<Type>),
    Object(Vec<Field>),
    Union(Vec<Type>),
}

#[derive(Clone, Debug)]
struct Field {
    name: String,
    optional: bool,
    ty: Type,
}

struct Member {
    ty: Type,
    start: usize,
}

impl Schema {
    /// Parse a type string, refusing syntax errors with 1-based line and column positions,
    /// non-empty JSON object text (read as JSON Schema), and unions with more than one object
    /// or array member.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if is_json_object_text(raw) {
            return Err(JSON_OBJECT_TEXT_REFUSAL.to_owned());
        }
        let mut cursor = Cursor::new(raw);
        cursor.skip_space();
        let (ty, _) = cursor.parse_union(0)?;
        cursor.skip_space();
        if cursor.at < cursor.src.len() {
            let token = cursor.unexpected_token_at(cursor.at);
            return Err(cursor.err(cursor.at, format!("unexpected {}", quote_token(token))));
        }
        Ok(Self {
            raw: raw.to_owned(),
            ty,
        })
    }

    /// The verbatim type text as given to [`Schema::parse`].
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Why `answer` does not fit this schema, ignoring unknown keys on object shapes.
    pub(crate) fn answer_misfit(&self, answer: &Value) -> Option<String> {
        misfit_at(&self.ty, answer, "answer", false)
    }

    /// Why `args` do not fit this schema, refusing unknown keys on object shapes while keeping
    /// `object` open and `{}` closed to all keys.
    pub(in crate::harness) fn args_misfit(&self, args: &Value) -> Option<String> {
        misfit_at(&self.ty, args, "args", true)
    }

    /// A placeholder JSON value derived from this type for `rimz workflow try`.
    pub(super) fn placeholder(&self) -> Value {
        self.ty.placeholder()
    }
}

impl Serialize for Schema {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for Schema {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(SchemaVisitor)
    }
}

struct SchemaVisitor;

impl<'de> Visitor<'de> for SchemaVisitor {
    type Value = Schema;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a type string such as `{ verdict: 'pass' | 'fail' }`")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Schema::parse(value).map_err(E::custom)
    }

    fn visit_map<A: MapAccess<'de>>(self, _map: A) -> Result<Self::Value, A::Error> {
        Err(serde::de::Error::custom(JSON_SCHEMA_REFUSAL))
    }
}

impl JsonSchema for Schema {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Schema".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type": "string"})
    }
}

fn is_json_object_text(raw: &str) -> bool {
    matches!(
        serde_json::from_str::<Value>(raw),
        Ok(Value::Object(map)) if !map.is_empty()
    )
}

struct Cursor<'a> {
    src: &'a str,
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, at: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.at..]
    }

    fn peek_byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.at).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Advance past ASCII whitespace and `//` line comments; return whether a line break passed.
    fn skip_space(&mut self) -> bool {
        let mut saw_newline = false;
        while let Some(byte) = self.peek_byte() {
            match byte {
                b' ' | b'\t' => self.at += 1,
                b'\n' => {
                    self.at += 1;
                    saw_newline = true;
                }
                b'\r' => {
                    self.at += 1;
                    if self.peek_byte() == Some(b'\n') {
                        self.at += 1;
                    }
                    saw_newline = true;
                }
                b'/' if self.rest().starts_with("//") => {
                    self.at += 2;
                    while let Some(comment_byte) = self.peek_byte() {
                        if comment_byte == b'\n' || comment_byte == b'\r' {
                            break;
                        }
                        self.at += 1;
                    }
                }
                _ => break,
            }
        }
        saw_newline
    }

    fn position_at(&self, offset: usize) -> (usize, usize) {
        let mut line = 1usize;
        let mut column = 1usize;
        let mut chars = self.src[..offset].chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\n' {
                line += 1;
                column = 1;
            } else if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        (line, column)
    }

    fn err(&self, offset: usize, message: impl fmt::Display) -> String {
        let (line, column) = self.position_at(offset);
        format!("line {line}, column {column}: {message}")
    }

    fn unexpected_token_at(&self, offset: usize) -> &'a str {
        let tail = &self.src[offset..];
        let mut chars = tail.chars();
        let Some(first) = chars.next() else {
            return "";
        };
        if is_ident_start(first) {
            let mut end = first.len_utf8();
            for ch in chars {
                if is_ident_continue(ch) {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            &tail[..end]
        } else {
            &tail[..first.len_utf8()]
        }
    }

    fn parse_union(&mut self, depth: usize) -> Result<(Type, usize), String> {
        let (mut members, reached) = self.parse_union_members(depth)?;
        if members.len() == 1
            && let Some(only) = members.pop()
        {
            return Ok((only.ty, reached));
        }
        let mut seen_object = false;
        let mut seen_array = false;
        for member in &members {
            if matches!(member.ty, Type::AnyObject | Type::Object(_)) {
                if seen_object {
                    return Err(self.err(
                        member.start,
                        "a union cannot contain more than one object type",
                    ));
                }
                seen_object = true;
            } else if matches!(member.ty, Type::Array(_)) {
                if seen_array {
                    return Err(self.err(
                        member.start,
                        "a union cannot contain more than one array type",
                    ));
                }
                seen_array = true;
            }
        }
        Ok((
            Type::Union(members.into_iter().map(|m| m.ty).collect()),
            reached,
        ))
    }

    fn parse_union_members(&mut self, depth: usize) -> Result<(Vec<Member>, usize), String> {
        let mut flat = Vec::new();
        let first_start = self.at;
        let (first, mut reached) = self.parse_postfix(depth)?;
        push_flattened(&mut flat, first, first_start);
        loop {
            // Restore when no `|` follows so newline separators between object fields survive.
            let saved = self.at;
            self.skip_space();
            if self.peek_byte() != Some(b'|') {
                self.at = saved;
                break;
            }
            self.at += 1;
            self.skip_space();
            let member_start = self.at;
            let (member, member_reached) = self.parse_postfix(depth)?;
            reached = reached.max(member_reached);
            push_flattened(&mut flat, member, member_start);
        }
        Ok((flat, reached))
    }

    fn parse_postfix(&mut self, depth: usize) -> Result<(Type, usize), String> {
        let (mut ty, mut reached) = self.parse_primary(depth)?;
        loop {
            // Restore when no `[` follows so newline separators between object fields survive.
            let saved = self.at;
            self.skip_space();
            if self.peek_byte() != Some(b'[') {
                self.at = saved;
                break;
            }
            if reached == MAX_DEPTH {
                return Err(self.err(self.at, "type nests deeper than 64 levels"));
            }
            reached += 1;
            self.at += 1;
            self.skip_space();
            if self.peek_byte() != Some(b']') {
                return Err(self.err(self.at, "expected `]` after `[`"));
            }
            self.at += 1;
            ty = Type::Array(Box::new(ty));
        }
        Ok((ty, reached))
    }

    fn parse_primary(&mut self, depth: usize) -> Result<(Type, usize), String> {
        let start = self.at;
        let Some(byte) = self.peek_byte() else {
            return Err(self.err(start, "expected a type"));
        };
        match byte {
            b'(' => {
                if depth == MAX_DEPTH {
                    return Err(self.err(start, "type nests deeper than 64 levels"));
                }
                self.at += 1;
                self.skip_space();
                let (inner, reached) = self.parse_union(depth + 1)?;
                self.skip_space();
                if self.peek_byte() != Some(b')') {
                    return Err(self.err(self.at, "expected `)`"));
                }
                self.at += 1;
                Ok((inner, reached))
            }
            b'{' => self.parse_object(depth),
            quote @ (b'\'' | b'"') => self
                .parse_string(quote)
                .map(|text| (Type::StringLit(text), depth)),
            b'-' | b'0'..=b'9' => self.parse_number().map(|ty| (ty, depth)),
            b')' | b'|' | b'}' | b',' | b';' | b']' => Err(self.err(start, "expected a type")),
            _ => {
                let Some(ch) = self.peek_char() else {
                    return Err(self.err(start, "expected a type"));
                };
                if !is_ident_start(ch) {
                    let token = self.unexpected_token_at(start);
                    return Err(self.err(
                        start,
                        format!("unexpected {}; expected a type", quote_token(token)),
                    ));
                }
                let ident = self.parse_ident();
                let ty = match ident {
                    "string" => Type::String,
                    "number" => Type::Number,
                    "integer" => Type::Integer,
                    "boolean" => Type::Boolean,
                    "null" => Type::Null,
                    "object" => Type::AnyObject,
                    "any" => Type::Any,
                    "true" => Type::BoolLit(true),
                    "false" => Type::BoolLit(false),
                    other => return Err(self.err(start, format!("unknown type `{other}`"))),
                };
                Ok((ty, depth))
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<(Type, usize), String> {
        let start = self.at;
        if depth == MAX_DEPTH {
            return Err(self.err(start, "type nests deeper than 64 levels"));
        }
        self.at += 1;
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        let mut reached = depth + 1;
        loop {
            self.skip_space();
            if self.peek_byte() == Some(b'}') {
                self.at += 1;
                return Ok((Type::Object(fields), reached));
            }
            let name_start = self.at;
            let name = match self.peek_byte() {
                Some(quote @ (b'\'' | b'"')) => self.parse_string(quote)?,
                Some(_) if self.peek_char().is_some_and(is_ident_start) => {
                    self.parse_ident().to_owned()
                }
                _ => return Err(self.err(name_start, "expected a field name or `}`")),
            };
            if !seen.insert(name.clone()) {
                return Err(self.err(name_start, format!("duplicate field `{name}`")));
            }
            self.skip_space();
            let optional = if self.peek_byte() == Some(b'?') {
                self.at += 1;
                self.skip_space();
                true
            } else {
                false
            };
            if self.peek_byte() != Some(b':') {
                return Err(self.err(self.at, format!("expected `:` after field `{name}`")));
            }
            self.at += 1;
            self.skip_space();
            let (ty, field_reached) = self.parse_union(depth + 1)?;
            reached = reached.max(field_reached);
            fields.push(Field {
                name: name.clone(),
                optional,
                ty,
            });
            let saw_newline = self.skip_space();
            match self.peek_byte() {
                Some(b'}') => {
                    self.at += 1;
                    return Ok((Type::Object(fields), reached));
                }
                Some(b',' | b';') => {
                    self.at += 1;
                }
                _ if saw_newline => {}
                _ => {
                    return Err(self.err(
                        self.at,
                        format!("expected `,`, `;`, newline, or `}}` after field `{name}`"),
                    ));
                }
            }
        }
    }

    fn parse_ident(&mut self) -> &'a str {
        let start = self.at;
        while let Some(ch) = self.peek_char() {
            if is_ident_continue(ch) {
                self.at += ch.len_utf8();
            } else {
                break;
            }
        }
        &self.src[start..self.at]
    }

    fn parse_string(&mut self, quote: u8) -> Result<String, String> {
        let start = self.at;
        self.at += 1;
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            if ch == '\n' || ch == '\r' {
                return Err(self.err(start, "unclosed string literal"));
            }
            if ch as u32 == u32::from(quote) {
                self.at += 1;
                return Ok(out);
            }
            if ch != '\\' {
                out.push(ch);
                self.at += ch.len_utf8();
                continue;
            }
            let esc_start = self.at;
            self.at += 1;
            let Some(esc) = self.peek_char() else {
                return Err(self.err(start, "unclosed string literal"));
            };
            if esc == '\n' || esc == '\r' {
                return Err(self.err(start, "unclosed string literal"));
            }
            self.at += esc.len_utf8();
            let decoded = match esc {
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                other => {
                    return Err(self.err(
                        esc_start,
                        format!("invalid escape `\\{other}` in string literal"),
                    ));
                }
            };
            out.push(decoded);
        }
        Err(self.err(start, "unclosed string literal"))
    }

    fn parse_number(&mut self) -> Result<Type, String> {
        let start = self.at;
        if self.peek_byte() == Some(b'-') {
            self.at += 1;
        }
        while let Some(byte) = self.peek_byte() {
            match byte {
                b'0'..=b'9' | b'.' => self.at += 1,
                b'e' | b'E' => {
                    self.at += 1;
                    if matches!(self.peek_byte(), Some(b'+' | b'-')) {
                        self.at += 1;
                    }
                }
                _ => break,
            }
        }
        while let Some(ch) = self.peek_char() {
            if is_ident_continue(ch) {
                self.at += ch.len_utf8();
            } else {
                break;
            }
        }
        let raw = &self.src[start..self.at];
        let value = serde_json::from_str::<Number>(raw)
            .map_err(|_| self.err(start, format!("invalid number literal `{raw}`")))?;
        Ok(Type::NumberLit {
            value,
            raw: raw.to_owned(),
        })
    }
}

fn push_flattened(flat: &mut Vec<Member>, ty: Type, start: usize) {
    match ty {
        Type::Union(inner) => {
            for item in inner {
                flat.push(Member { ty: item, start });
            }
        }
        other => flat.push(Member { ty: other, start }),
    }
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
}

fn quote_token(token: &str) -> String {
    if token.contains('`') {
        format!("`` {token} ``")
    } else {
        format!("`{token}`")
    }
}

impl Type {
    fn describe(&self) -> String {
        match self {
            Self::String => "string".to_owned(),
            Self::Number => "number".to_owned(),
            Self::Integer => "integer".to_owned(),
            Self::Boolean => "boolean".to_owned(),
            Self::Null => "null".to_owned(),
            Self::Any => "any".to_owned(),
            Self::AnyObject | Self::Object(_) => "object".to_owned(),
            Self::StringLit(text) => format_single_quoted(text),
            Self::NumberLit { raw, .. } => raw.clone(),
            Self::BoolLit(value) => value.to_string(),
            Self::Array(inner) => {
                if matches!(inner.as_ref(), Self::Union(_)) {
                    format!("({})[]", inner.describe())
                } else {
                    format!("{}[]", inner.describe())
                }
            }
            Self::Union(members) => members
                .iter()
                .map(Self::describe)
                .collect::<Vec<_>>()
                .join(" | "),
        }
    }

    fn placeholder(&self) -> Value {
        match self {
            Self::String => Value::String(String::new()),
            Self::Number | Self::Integer => Value::Number(0.into()),
            Self::Boolean => Value::Bool(false),
            Self::Null => Value::Null,
            Self::Any | Self::AnyObject => Value::Object(Map::new()),
            Self::StringLit(text) => Value::String(text.clone()),
            Self::NumberLit { value, .. } => Value::Number(value.clone()),
            Self::BoolLit(value) => Value::Bool(*value),
            Self::Array(_) => Value::Array(Vec::new()),
            Self::Object(fields) => {
                let mut map = Map::new();
                for field in fields {
                    if !field.optional {
                        map.insert(field.name.clone(), field.ty.placeholder());
                    }
                }
                Value::Object(map)
            }
            Self::Union(members) => members.first().map_or(Value::Null, Self::placeholder),
        }
    }
}

fn format_single_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        match ch {
            '\'' => out.push_str(r"\'"),
            '\\' => out.push_str(r"\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn fits_scalar(ty: &Type, value: &Value) -> bool {
    match ty {
        Type::Any => true,
        Type::String => value.is_string(),
        Type::Number => value.is_number(),
        Type::Integer => value.as_number().is_some_and(is_integer),
        Type::Boolean => value.is_boolean(),
        Type::Null => value.is_null(),
        Type::AnyObject => value.is_object(),
        Type::StringLit(expected) => value.as_str() == Some(expected.as_str()),
        Type::NumberLit {
            value: expected, ..
        } => matches!(
            (value.as_number().and_then(Number::as_f64), expected.as_f64()),
            (Some(a), Some(b)) if a == b
        ),
        Type::BoolLit(expected) => value.as_bool() == Some(*expected),
        Type::Array(_) | Type::Object(_) | Type::Union(_) => false,
    }
}

fn misfit_at(ty: &Type, value: &Value, at: &str, strict: bool) -> Option<String> {
    match ty {
        Type::Array(inner) => {
            let Some(items) = value.as_array() else {
                return Some(format!("`{at}` is not `{}`", ty.describe()));
            };
            for (index, item) in items.iter().enumerate() {
                let next = format!("{at}[{index}]");
                if let Some(reason) = misfit_at(inner, item, &next, strict) {
                    return Some(reason);
                }
            }
            None
        }
        Type::Object(fields) => {
            let Some(map) = value.as_object() else {
                return Some(format!("`{at}` is not `object`"));
            };
            if strict {
                for key in map.keys() {
                    if !fields.iter().any(|field| field.name == *key) {
                        return Some(unknown_key_refusal(at, key, fields));
                    }
                }
            }
            for field in fields {
                match map.get(&field.name) {
                    Some(entry) => {
                        let next = format!("{at}.{}", field.name);
                        if let Some(reason) = misfit_at(&field.ty, entry, &next, strict) {
                            return Some(reason);
                        }
                    }
                    None if !field.optional => {
                        return Some(format!("`{at}` lacks the required `{}`", field.name));
                    }
                    None => {}
                }
            }
            None
        }
        Type::Union(members) => {
            let mut detailed = None;
            for member in members {
                match misfit_at(member, value, at, strict) {
                    None => return None,
                    Some(reason)
                        if (value.is_object() && matches!(member, Type::Object(_)))
                            || (value.is_array() && matches!(member, Type::Array(_))) =>
                    {
                        detailed = Some(reason);
                    }
                    Some(_) => {}
                }
            }
            Some(detailed.unwrap_or_else(|| format!("`{at}` is not `{}`", ty.describe())))
        }
        other => {
            if fits_scalar(other, value) {
                None
            } else {
                Some(format!("`{at}` is not `{}`", other.describe()))
            }
        }
    }
}

fn unknown_key_refusal(at: &str, unknown: &str, fields: &[Field]) -> String {
    let mut allowed: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
    allowed.sort_unstable();
    match allowed.as_slice() {
        [] => format!("`{at}` has unknown key `{unknown}`; expected no keys"),
        [only] => format!("`{at}` has unknown key `{unknown}`; expected only `{only}`"),
        many => {
            let names = many
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("`{at}` has unknown key `{unknown}`; expected one of {names}")
        }
    }
}

fn is_integer(number: &Number) -> bool {
    number.is_i64()
        || number.is_u64()
        || number
            .as_f64()
            .is_some_and(|value| value.is_finite() && value.fract() == 0.0)
}

#[cfg(test)]
mod tests;
