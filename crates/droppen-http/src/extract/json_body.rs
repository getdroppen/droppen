//! Fail-closed JSON body deserialization with schema-allowlisted error paths.
//!
//! Only compile-time static struct field names (from `deserialize_struct` and
//! `VariantAccess::struct_variant`) and sequence indices can ever appear in a
//! formatted path. Dynamic map keys (`HashMap`, `BTreeMap`, `#[serde(flatten)]`,
//! custom key types) are represented solely as `<key>`, making it impossible by
//! construction for user-supplied keys or values to leak into HTTP `400` bodies.

use std::cell::RefCell;
use std::error::Error as StdError;
use std::fmt::{self, Write as _};

use serde::de::{self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};

/// A sanitized JSON deserialization error safe to return in an HTTP `400` body.
///
/// Its [`fmt::Display`] output contains only compile-time schema field names,
/// array indices, `<key>` placeholders for dynamic map keys, and allowlisted
/// error categories (or a line/column location for syntax errors). It never
/// echoes raw input values or unrecognized keys/variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonBodyError(String);

impl JsonBodyError {
    /// Consume the error and return the sanitized message string.
    pub fn into_message(self) -> String {
        self.0
    }

    /// Borrow the sanitized message string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JsonBodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for JsonBodyError {}

/// Deserialize a JSON byte slice into `T`, returning a fail-closed, sanitized
/// [`JsonBodyError`] suitable for an HTTP `400` response body.
///
/// Trailing non-whitespace tokens are rejected just like `serde_json::from_slice`.
/// Errors never echo raw input values, dynamic map keys, or unrecognized
/// field/variant names, and nothing is written to logs.
pub fn deserialize_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, JsonBodyError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let track = PathTracker::new();
    let value = match T::deserialize(SafeDeserializer::new(&mut deserializer, &track)) {
        Ok(value) => value,
        Err(err) => return Err(JsonBodyError(sanitize_json_error(&track.into_path(), &err))),
    };
    if let Err(err) = deserializer.end() {
        return Err(JsonBodyError(format_syntax_error(&err)));
    }
    Ok(value)
}

#[derive(Clone, Copy)]
enum SafeSegment {
    Field(&'static str),
    Index(usize),
    MapKey,
}

struct PathTracker {
    stack: RefCell<Vec<SafeSegment>>,
    recorded: RefCell<Option<Vec<SafeSegment>>>,
}

impl PathTracker {
    fn new() -> Self {
        Self {
            stack: RefCell::new(Vec::new()),
            recorded: RefCell::new(None),
        }
    }

    fn enter(&self, segment: SafeSegment) -> SegmentGuard<'_> {
        self.stack.borrow_mut().push(segment);
        SegmentGuard(self)
    }

    fn pop(&self) {
        self.stack.borrow_mut().pop();
    }

    fn record(&self) {
        let mut recorded = self.recorded.borrow_mut();
        if recorded.is_none() {
            *recorded = Some(self.stack.borrow().clone());
        }
    }

    fn into_path(self) -> Vec<SafeSegment> {
        self.recorded.into_inner().unwrap_or_default()
    }
}

struct SegmentGuard<'a>(&'a PathTracker);

impl Drop for SegmentGuard<'_> {
    fn drop(&mut self) {
        self.0.pop();
    }
}

struct SafeDeserializer<'a, D> {
    de: D,
    track: &'a PathTracker,
}

impl<'a, D> SafeDeserializer<'a, D> {
    fn new(de: D, track: &'a PathTracker) -> Self {
        Self { de, track }
    }
}

macro_rules! forward_safe_de {
    ($($method:ident($($arg:ident: $ty:ty),*)),+ $(,)?) => {$(
        fn $method<V: Visitor<'de>>(self, $($arg: $ty,)* visitor: V) -> Result<V::Value, Self::Error> {
            let track = self.track;
            let result = self.de.$method($($arg,)* SafeVisitor::plain(visitor, track));
            if result.is_err() {
                track.record();
            }
            result
        }
    )+};
}

impl<'a, 'de, D: Deserializer<'de>> Deserializer<'de> for SafeDeserializer<'a, D> {
    type Error = D::Error;

    forward_safe_de!(
        deserialize_any(),
        deserialize_bool(),
        deserialize_i8(),
        deserialize_i16(),
        deserialize_i32(),
        deserialize_i64(),
        deserialize_i128(),
        deserialize_u8(),
        deserialize_u16(),
        deserialize_u32(),
        deserialize_u64(),
        deserialize_u128(),
        deserialize_f32(),
        deserialize_f64(),
        deserialize_char(),
        deserialize_str(),
        deserialize_string(),
        deserialize_bytes(),
        deserialize_byte_buf(),
        deserialize_option(),
        deserialize_unit(),
        deserialize_unit_struct(name: &'static str),
        deserialize_newtype_struct(name: &'static str),
        deserialize_seq(),
        deserialize_tuple(len: usize),
        deserialize_tuple_struct(name: &'static str, len: usize),
        deserialize_map(),
        deserialize_enum(name: &'static str, variants: &'static [&'static str]),
        deserialize_identifier(),
        deserialize_ignored_any(),
    );

    fn deserialize_struct<V: Visitor<'de>>(self, name: &'static str, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        let track = self.track;
        let result = self.de.deserialize_struct(name, fields, SafeVisitor::for_struct(visitor, track, fields));
        if result.is_err() {
            track.record();
        }
        result
    }

    fn is_human_readable(&self) -> bool {
        self.de.is_human_readable()
    }
}

struct SafeVisitor<'a, V> {
    delegate: V,
    track: &'a PathTracker,
    struct_fields: Option<&'static [&'static str]>,
}

impl<'a, V> SafeVisitor<'a, V> {
    fn plain(delegate: V, track: &'a PathTracker) -> Self {
        Self {
            delegate,
            track,
            struct_fields: None,
        }
    }

    fn for_struct(delegate: V, track: &'a PathTracker, fields: &'static [&'static str]) -> Self {
        Self {
            delegate,
            track,
            struct_fields: Some(fields),
        }
    }
}

macro_rules! forward_safe_visit {
    ($($method:ident($($arg:ident: $ty:ty),*)),+ $(,)?) => {$(
        fn $method<E: de::Error>(self $(, $arg: $ty)*) -> Result<Self::Value, E> {
            let result = self.delegate.$method($($arg),*);
            if result.is_err() {
                self.track.record();
            }
            result
        }
    )+};
}

impl<'a, 'de, V: Visitor<'de>> Visitor<'de> for SafeVisitor<'a, V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.delegate.expecting(formatter)
    }

    forward_safe_visit!(
        visit_bool(v: bool),
        visit_i8(v: i8),
        visit_i16(v: i16),
        visit_i32(v: i32),
        visit_i64(v: i64),
        visit_i128(v: i128),
        visit_u8(v: u8),
        visit_u16(v: u16),
        visit_u32(v: u32),
        visit_u64(v: u64),
        visit_u128(v: u128),
        visit_f32(v: f32),
        visit_f64(v: f64),
        visit_char(v: char),
        visit_str(v: &str),
        visit_borrowed_str(v: &'de str),
        visit_string(v: String),
        visit_bytes(v: &[u8]),
        visit_borrowed_bytes(v: &'de [u8]),
        visit_byte_buf(v: Vec<u8>),
        visit_none(),
        visit_unit(),
    );

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let de = SafeDeserializer::new(deserializer, self.track);
        let track = self.track;
        let result = self.delegate.visit_some(de);
        if result.is_err() {
            track.record();
        }
        result
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let de = SafeDeserializer::new(deserializer, self.track);
        let track = self.track;
        let result = self.delegate.visit_newtype_struct(de);
        if result.is_err() {
            track.record();
        }
        result
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let result = self.delegate.visit_seq(SafeSeqAccess {
            delegate: seq,
            track: self.track,
            index: 0,
        });
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let result = self.delegate.visit_map(SafeMapAccess {
            delegate: map,
            track: self.track,
            struct_fields: self.struct_fields,
            current_field: None,
        });
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        let result = self.delegate.visit_enum(SafeEnumAccess {
            delegate: data,
            track: self.track,
        });
        if result.is_err() {
            self.track.record();
        }
        result
    }
}

struct TrackedSeed<'a, S> {
    seed: S,
    track: &'a PathTracker,
}

impl<'a, 'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for TrackedSeed<'a, S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let result = self.seed.deserialize(SafeDeserializer::new(deserializer, self.track));
        if result.is_err() {
            self.track.record();
        }
        result
    }
}

struct SafeSeqAccess<'a, A> {
    delegate: A,
    track: &'a PathTracker,
    index: usize,
}

impl<'a, 'de, A: SeqAccess<'de>> SeqAccess<'de> for SafeSeqAccess<'a, A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        let index = self.index;
        self.index += 1;
        let _guard = self.track.enter(SafeSegment::Index(index));
        let result = self.delegate.next_element_seed(TrackedSeed { seed, track: self.track });
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn size_hint(&self) -> Option<usize> {
        self.delegate.size_hint()
    }
}

struct SafeMapAccess<'a, A> {
    delegate: A,
    track: &'a PathTracker,
    struct_fields: Option<&'static [&'static str]>,
    current_field: Option<&'static str>,
}

impl<'a, 'de, A: MapAccess<'de>> MapAccess<'de> for SafeMapAccess<'a, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        match self.struct_fields {
            Some(fields) => {
                self.current_field = None;
                let result = self.delegate.next_key_seed(CaptureStructFieldSeed {
                    seed,
                    fields,
                    captured: &mut self.current_field,
                });
                if result.is_err() {
                    self.track.record();
                }
                result
            }
            None => {
                let _guard = self.track.enter(SafeSegment::MapKey);
                let result = self.delegate.next_key_seed(seed);
                if result.is_err() {
                    self.track.record();
                }
                result
            }
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        let segment = self.current_field.take().map_or(SafeSegment::MapKey, SafeSegment::Field);
        let _guard = self.track.enter(segment);
        let result = self.delegate.next_value_seed(TrackedSeed { seed, track: self.track });
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn size_hint(&self) -> Option<usize> {
        self.delegate.size_hint()
    }
}

struct SafeEnumAccess<'a, A> {
    delegate: A,
    track: &'a PathTracker,
}

impl<'a, 'de, A: EnumAccess<'de>> EnumAccess<'de> for SafeEnumAccess<'a, A> {
    type Error = A::Error;
    type Variant = SafeVariantAccess<'a, A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error> {
        match self.delegate.variant_seed(seed) {
            Ok((value, variant)) => Ok((
                value,
                SafeVariantAccess {
                    delegate: variant,
                    track: self.track,
                },
            )),
            Err(err) => {
                self.track.record();
                Err(err)
            }
        }
    }
}

struct SafeVariantAccess<'a, A> {
    delegate: A,
    track: &'a PathTracker,
}

impl<'a, 'de, A: VariantAccess<'de>> VariantAccess<'de> for SafeVariantAccess<'a, A> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        let result = self.delegate.unit_variant();
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Self::Error> {
        let result = self.delegate.newtype_variant_seed(TrackedSeed { seed, track: self.track });
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        let result = self.delegate.tuple_variant(len, SafeVisitor::plain(visitor, self.track));
        if result.is_err() {
            self.track.record();
        }
        result
    }

    fn struct_variant<V: Visitor<'de>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        let result = self.delegate.struct_variant(fields, SafeVisitor::for_struct(visitor, self.track, fields));
        if result.is_err() {
            self.track.record();
        }
        result
    }
}

/// Captures a struct key **only** when it exactly matches a compile-time static
/// field name in `fields`, storing the `&'static str` from `fields` rather than
/// any user-supplied string.
struct CaptureStructFieldSeed<'a, S> {
    seed: S,
    fields: &'static [&'static str],
    captured: &'a mut Option<&'static str>,
}

impl<'a, 'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for CaptureStructFieldSeed<'a, S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.seed.deserialize(CaptureStructFieldDe {
            de: deserializer,
            fields: self.fields,
            captured: self.captured,
        })
    }
}

struct CaptureStructFieldDe<'a, D> {
    de: D,
    fields: &'static [&'static str],
    captured: &'a mut Option<&'static str>,
}

macro_rules! forward_capture_de {
    ($($method:ident($($arg:ident: $ty:ty),*)),+ $(,)?) => {$(
        fn $method<V: Visitor<'de>>(self, $($arg: $ty,)* visitor: V) -> Result<V::Value, Self::Error> {
            self.de.$method($($arg,)* CaptureStructFieldVisitor {
                delegate: visitor,
                fields: self.fields,
                captured: self.captured,
            })
        }
    )+};
}

impl<'a, 'de, D: Deserializer<'de>> Deserializer<'de> for CaptureStructFieldDe<'a, D> {
    type Error = D::Error;

    forward_capture_de!(
        deserialize_any(),
        deserialize_bool(),
        deserialize_i8(),
        deserialize_i16(),
        deserialize_i32(),
        deserialize_i64(),
        deserialize_i128(),
        deserialize_u8(),
        deserialize_u16(),
        deserialize_u32(),
        deserialize_u64(),
        deserialize_u128(),
        deserialize_f32(),
        deserialize_f64(),
        deserialize_char(),
        deserialize_str(),
        deserialize_string(),
        deserialize_bytes(),
        deserialize_byte_buf(),
        deserialize_option(),
        deserialize_unit(),
        deserialize_unit_struct(name: &'static str),
        deserialize_newtype_struct(name: &'static str),
        deserialize_seq(),
        deserialize_tuple(len: usize),
        deserialize_tuple_struct(name: &'static str, len: usize),
        deserialize_map(),
        deserialize_struct(name: &'static str, fields: &'static [&'static str]),
        deserialize_enum(name: &'static str, variants: &'static [&'static str]),
        deserialize_identifier(),
        deserialize_ignored_any(),
    );

    fn is_human_readable(&self) -> bool {
        self.de.is_human_readable()
    }
}

struct CaptureStructFieldVisitor<'a, V> {
    delegate: V,
    fields: &'static [&'static str],
    captured: &'a mut Option<&'static str>,
}

impl<V> CaptureStructFieldVisitor<'_, V> {
    fn match_static_field(&mut self, key: &str) {
        if let Some(matched) = self.fields.iter().copied().find(|&field| field == key) {
            *self.captured = Some(matched);
        }
    }
}

macro_rules! forward_capture_visit {
    ($($method:ident($($arg:ident: $ty:ty),*)),+ $(,)?) => {$(
        fn $method<E: de::Error>(self $(, $arg: $ty)*) -> Result<Self::Value, E> {
            self.delegate.$method($($arg),*)
        }
    )+};
}

impl<'a, 'de, V: Visitor<'de>> Visitor<'de> for CaptureStructFieldVisitor<'a, V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.delegate.expecting(formatter)
    }

    forward_capture_visit!(
        visit_bool(v: bool),
        visit_i8(v: i8),
        visit_i16(v: i16),
        visit_i32(v: i32),
        visit_i64(v: i64),
        visit_i128(v: i128),
        visit_u8(v: u8),
        visit_u16(v: u16),
        visit_u32(v: u32),
        visit_u64(v: u64),
        visit_u128(v: u128),
        visit_f32(v: f32),
        visit_f64(v: f64),
        visit_char(v: char),
        visit_none(),
        visit_unit(),
    );

    fn visit_str<E: de::Error>(mut self, v: &str) -> Result<Self::Value, E> {
        self.match_static_field(v);
        self.delegate.visit_str(v)
    }

    fn visit_borrowed_str<E: de::Error>(mut self, v: &'de str) -> Result<Self::Value, E> {
        self.match_static_field(v);
        self.delegate.visit_borrowed_str(v)
    }

    fn visit_string<E: de::Error>(mut self, v: String) -> Result<Self::Value, E> {
        self.match_static_field(&v);
        self.delegate.visit_string(v)
    }

    fn visit_bytes<E: de::Error>(mut self, v: &[u8]) -> Result<Self::Value, E> {
        if let Ok(key) = std::str::from_utf8(v) {
            self.match_static_field(key);
        }
        self.delegate.visit_bytes(v)
    }

    fn visit_borrowed_bytes<E: de::Error>(mut self, v: &'de [u8]) -> Result<Self::Value, E> {
        if let Ok(key) = std::str::from_utf8(v) {
            self.match_static_field(key);
        }
        self.delegate.visit_borrowed_bytes(v)
    }

    fn visit_byte_buf<E: de::Error>(mut self, v: Vec<u8>) -> Result<Self::Value, E> {
        if let Ok(key) = std::str::from_utf8(&v) {
            self.match_static_field(key);
        }
        self.delegate.visit_byte_buf(v)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.delegate.visit_some(deserializer)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.delegate.visit_newtype_struct(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.delegate.visit_seq(seq)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.delegate.visit_map(map)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.delegate.visit_enum(data)
    }
}

fn sanitize_json_error(path: &[SafeSegment], err: &serde_json::Error) -> String {
    match err.classify() {
        serde_json::error::Category::Data => sanitize_data_error(path, err),
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof | serde_json::error::Category::Io => format_syntax_error(err),
    }
}

fn format_syntax_error(err: &serde_json::Error) -> String {
    if err.line() > 0 {
        format!("invalid JSON syntax (at line {} column {})", err.line(), err.column())
    } else {
        "invalid JSON syntax".to_string()
    }
}

enum DataErrorKind<'a> {
    Simple(&'static str),
    MissingField(Option<&'a str>),
    DuplicateField(Option<&'a str>),
}

impl DataErrorKind<'_> {
    fn label(&self) -> &'static str {
        match self {
            Self::Simple(label) => label,
            Self::MissingField(_) => "missing field",
            Self::DuplicateField(_) => "duplicate field",
        }
    }
}

fn sanitize_data_error(path: &[SafeSegment], err: &serde_json::Error) -> String {
    let raw = err.to_string();
    let core = strip_line_col_suffix(&raw);
    let kind = classify_data_error(core);
    match format_safe_path(path, &kind) {
        Some(safe_path) => format!("{safe_path}: {}", kind.label()),
        None => format!("invalid JSON body: {}", kind.label()),
    }
}

fn strip_line_col_suffix(message: &str) -> &str {
    let Some((prefix, rest)) = message.rsplit_once(" at line ") else {
        return message;
    };
    let Some((line, col)) = rest.split_once(" column ") else {
        return message;
    };
    if !line.is_empty() && !col.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) && col.bytes().all(|b| b.is_ascii_digit()) {
        prefix
    } else {
        message
    }
}

/// What a type that takes one of several fields says, as its whole error, of a
/// value with none of them or more than one. It is passed on as it is.
pub const ONE_FIELD: &str = "exactly one field is allowed";

/// Classify a `serde_json` data error into a fixed allowlist of safe labels.
///
/// `serde_json::Error` does not expose a structured enum for `Category::Data`
/// errors, so classification relies on `serde::de::Error`'s standard Display
/// prefixes. Everything after the prefix (raw values, unknown keys/variants,
/// custom error payloads) is discarded, and any unrecognized message falls back
/// fail-closed to `"invalid value"`.
fn classify_data_error(core: &str) -> DataErrorKind<'_> {
    if core.starts_with("invalid type:") {
        DataErrorKind::Simple("invalid type")
    } else if core.starts_with("invalid value:") {
        DataErrorKind::Simple("invalid value")
    } else if core.starts_with("invalid length ") {
        DataErrorKind::Simple("invalid length")
    } else if core.starts_with("unknown variant ") {
        DataErrorKind::Simple("unknown variant")
    } else if core.starts_with("unknown field ") {
        DataErrorKind::Simple("unknown field")
    } else if core.starts_with("missing field `") {
        DataErrorKind::MissingField(extract_static_field(core, "missing field `"))
    } else if core.starts_with("duplicate field `") {
        DataErrorKind::DuplicateField(extract_static_field(core, "duplicate field `"))
    } else if core.starts_with("number out of range") {
        DataErrorKind::Simple("number out of range")
    } else if core == ONE_FIELD {
        DataErrorKind::Simple(ONE_FIELD)
    } else {
        DataErrorKind::Simple("invalid value")
    }
}

fn extract_static_field<'a>(core: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = core.strip_prefix(prefix)?;
    let name = rest.strip_suffix('`')?;
    is_safe_identifier(name).then_some(name)
}

fn is_safe_identifier(segment: &str) -> bool {
    let Some((&first, rest)) = segment.as_bytes().split_first() else {
        return false;
    };
    rest.len() < 48 && (first.is_ascii_alphabetic() || first == b'_') && rest.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn format_safe_path(segments: &[SafeSegment], kind: &DataErrorKind<'_>) -> Option<String> {
    let mut out = String::new();
    for segment in segments {
        match segment {
            SafeSegment::Index(index) => {
                let _ = write!(out, "[{index}]");
            }
            SafeSegment::Field(name) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(name);
            }
            SafeSegment::MapKey => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str("<key>");
            }
        }
    }

    if let DataErrorKind::MissingField(Some(field)) | DataErrorKind::DuplicateField(Some(field)) = kind {
        let already_tail = matches!(segments.last(), Some(SafeSegment::Field(name)) if *name == *field);
        if !already_tail {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(field);
        }
    }

    (!out.is_empty()).then_some(out)
}
