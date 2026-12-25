//! Parse UTF-16 code units straight into the current realm. No JS lexer,
//! intermediate syntax tree or evaluation, even for a callable reviver.
use crate::{
    Context, JsNativeError, JsObject, JsResult, JsStr, JsString, JsValue,
    builtins::{Array, OrdinaryObject},
    object::IndexedProperties,
    property::CompletePropertyDescriptor,
};
use rustc_hash::FxHashMap;
use thin_vec::ThinVec;

mod revive;

// A postorder arena keeps source tracking and its destruction off the
// native stack. Only a callable reviver needs records or child indices.
enum Source {
    Primitive(JsString),
    Array(Vec<usize>),
    Object(FxHashMap<JsString, usize>),
}

struct Record {
    value: JsValue,
    source: Source,
}

enum Frame {
    Array(ThinVec<JsValue>, Vec<usize>),
    Object(JsObject, JsString, FxHashMap<JsString, usize>),
}

pub(crate) fn parse(
    text: &JsString,
    reviver: Option<&JsObject>,
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let mut reader = Reader {
        text: text.as_str(),
        pos: 0,
    };
    let mut records = Vec::new();
    let value = reader.read(ctx, reviver.is_some().then_some(&mut records))?;
    if let Some(reviver) = reviver {
        revive::walk(value, reviver, &records, ctx)
    } else {
        Ok(value)
    }
}

struct Reader<'a> {
    text: JsStr<'a>,
    pos: usize,
}

impl Reader<'_> {
    // Only ASCII has structural meaning. Neither a non-ASCII code unit
    // nor end of input can match a JSON token outside a string.
    fn peek(&self) -> u8 {
        self.text
            .get(self.pos)
            .and_then(|u| u8::try_from(u).ok())
            .unwrap_or(0xff)
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.peek() != byte {
            return false;
        }
        self.pos += 1;
        true
    }

    fn ws(&mut self) {
        while matches!(self.peek(), b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }

    #[cold]
    fn error(&self, message: &str) -> crate::JsError {
        let (mut line, mut column) = (1, 1);
        for u in self.text.get_expect(..self.pos).iter() {
            if u == 10 {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        JsNativeError::syntax()
            .with_message(format!("{message} at line {line} column {column}"))
            .into()
    }

    fn read(&mut self, ctx: &Context, mut records: Option<&mut Vec<Record>>) -> JsResult<JsValue> {
        let mut stack = Vec::new();
        'value: loop {
            self.ws();
            let start = self.pos;
            let mut value = match self.peek() {
                b'[' | b'{' => {
                    let (mut frame, end) = if self.take(b'[') {
                        (Frame::Array(ThinVec::new(), Vec::new()), b']')
                    } else {
                        self.pos += 1;
                        let obj = ctx
                            .intrinsics()
                            .templates()
                            .ordinary_object()
                            .create(OrdinaryObject, Vec::new());
                        (
                            Frame::Object(obj, JsString::default(), FxHashMap::default()),
                            b'}',
                        )
                    };
                    self.ws();
                    if !self.take(end) {
                        if let Frame::Object(_, key, _) = &mut frame {
                            *key = self.key()?;
                        }
                        stack.push(frame);
                        continue;
                    }
                    frame.finish(ctx, records.as_deref_mut())
                }
                _ => {
                    let value = self.primitive()?;
                    if let Some(nodes) = &mut records {
                        nodes.push(Record {
                            value: value.clone(),
                            source: Source::Primitive(self.text.get_expect(start..self.pos).into()),
                        });
                    }
                    value
                }
            };

            loop {
                self.ws();
                let Some(frame) = stack.last_mut() else {
                    if self.pos != self.text.len() {
                        return Err(self.error("trailing characters"));
                    }
                    return Ok(value);
                };
                let child = records.as_ref().map(|r| r.len() - 1);
                match frame {
                    Frame::Array(items, indices) => {
                        items.push(value);
                        if let Some(id) = child {
                            indices.push(id);
                        }
                        if self.take(b',') {
                            continue 'value;
                        }
                        if !self.take(b']') {
                            return Err(self.error("expected ',' or ']'"));
                        }
                    }
                    Frame::Object(obj, key, indices) => {
                        if let Some(id) = child {
                            indices.insert(key.clone(), id);
                        }
                        // Own data properties bypass inherited setters, including __proto__.
                        obj.insert(
                            std::mem::take(key),
                            CompletePropertyDescriptor::Data {
                                value,
                                writable: true,
                                enumerable: true,
                                configurable: true,
                            },
                        );
                        if self.take(b',') {
                            self.ws();
                            *key = self.key()?;
                            continue 'value;
                        }
                        if !self.take(b'}') {
                            return Err(self.error("expected ',' or '}'"));
                        }
                    }
                }
                value = stack
                    .pop()
                    .expect("open container")
                    .finish(ctx, records.as_deref_mut());
            }
        }
    }

    fn key(&mut self) -> JsResult<JsString> {
        let key = self.string()?;
        self.ws();
        if !self.take(b':') {
            return Err(self.error("expected ':'"));
        }
        Ok(key)
    }

    fn primitive(&mut self) -> JsResult<JsValue> {
        let (word, value) = match self.peek() {
            b'"' => return self.string().map(JsValue::from),
            b'-' | b'0'..=b'9' => return self.number(),
            b'n' => ("null", JsValue::null()),
            b'f' => ("false", false.into()),
            b't' => ("true", true.into()),
            _ => return Err(self.error("expected value")),
        };
        for byte in word.bytes() {
            if !self.take(byte) {
                return Err(self.error("expected ident"));
            }
        }
        Ok(value)
    }

    fn digits(&mut self) -> JsResult<()> {
        let start = self.pos;
        while self.peek().is_ascii_digit() {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(self.error("invalid number"));
        }
        Ok(())
    }

    fn number(&mut self) -> JsResult<JsValue> {
        let start = self.pos;
        let negative = self.take(b'-');
        let first = self.pos;
        if !self.take(b'0') {
            self.digits()?;
        }
        let end = self.pos;
        if self.take(b'.') {
            self.digits()?;
        }
        if self.take(b'e') || self.take(b'E') {
            if !self.take(b'+') {
                self.take(b'-');
            }
            self.digits()?;
        }
        if self.pos == end && end - first <= 9 {
            let mut n = 0;
            for digit in self.text.get_expect(first..end).iter() {
                n = n * 10 + i32::from(digit) - 48;
            }
            if negative && n == 0 {
                return Ok((-0.0).into());
            }
            return Ok(if negative { -n } else { n }.into());
        }
        // Parse the entire decimal once, preserving rounding, signed
        // underflow and overflow to infinity.
        let token = self.text.get_expect(start..self.pos);
        let buf;
        let text = if let Some(raw) = token.as_latin1() {
            std::str::from_utf8(raw).expect("ASCII number")
        } else {
            buf = token.to_std_string().expect("ASCII number");
            &buf
        };
        text.parse::<f64>()
            .map(JsValue::from)
            .map_err(|_| self.error("invalid number"))
    }

    fn string(&mut self) -> JsResult<JsString> {
        if !self.take(b'"') {
            return Err(self.error("expected string"));
        }
        let mut start = self.pos;
        let mut decoded = Vec::new();
        while let Some(unit) = self.text.get(self.pos) {
            match unit {
                0..=31 => return Err(self.error("control character in string")),
                34 => {
                    let tail = self.text.get_expect(start..self.pos);
                    self.pos += 1;
                    if decoded.is_empty() {
                        return Ok(tail.into());
                    }
                    decoded.extend(tail.iter());
                    return Ok(JsString::from(decoded.as_slice()));
                }
                92 => {
                    decoded.extend(self.text.get_expect(start..self.pos).iter());
                    self.pos += 1;
                    decoded.push(self.escape()?);
                    start = self.pos;
                }
                _ => self.pos += 1,
            }
        }
        Err(self.error("unterminated string"))
    }

    fn escape(&mut self) -> JsResult<u16> {
        let unit = match self.peek() {
            b @ (b'"' | b'/' | b'\\') => u16::from(b),
            b'b' => 8,
            b'f' => 12,
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'u' => {
                self.pos += 1;
                let mut n = 0;
                for _ in 0..4 {
                    let digit = match self.peek() {
                        b @ b'0'..=b'9' => b - b'0',
                        b @ b'a'..=b'f' => b - b'a' + 10,
                        b @ b'A'..=b'F' => b - b'A' + 10,
                        _ => return Err(self.error("invalid escape")),
                    };
                    n = (n << 4) | u16::from(digit);
                    self.pos += 1;
                }
                return Ok(n);
            }
            _ => return Err(self.error("invalid escape")),
        };
        self.pos += 1;
        Ok(unit)
    }
}

impl Frame {
    fn finish(self, ctx: &Context, records: Option<&mut Vec<Record>>) -> JsValue {
        let (value, source) = match self {
            Self::Array(items, indices) => {
                let array = ctx
                    .intrinsics()
                    .templates()
                    .array()
                    .create_with_indexed_properties(
                        Array,
                        vec![items.len().into()],
                        IndexedProperties::from_dense_js_value(items),
                    );
                (JsValue::from(array), Source::Array(indices))
            }
            Self::Object(obj, _, indices) => (obj.into(), Source::Object(indices)),
        };
        if let Some(nodes) = records {
            nodes.push(Record {
                value: value.clone(),
                source,
            });
        }
        value
    }
}
