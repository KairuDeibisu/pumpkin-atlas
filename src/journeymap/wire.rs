//! The encoding of messages: numbers, texts and NBT as Minecraft writes them.
//!
//! NBT is read into and written from JSON values. Bytes are booleans, as the mod uses them for
//! nothing else.

use serde_json::{Map, Number, Value};

const DEPTH: u8 = 16;

/// As many bytes as it needs, 7 bits in each.
pub fn number(out: &mut Vec<u8>, mut value: u32) {
    while value > 0x7F {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn text(out: &mut Vec<u8>, text: &str) {
    number(out, text.len() as u32);
    out.extend(text.as_bytes());
}

pub fn nbt(out: &mut Vec<u8>, value: &Value) {
    out.push(kind(value));
    payload(out, value);
}

fn kind(value: &Value) -> u8 {
    match value {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(n) if n.is_f64() => 5,
        Value::Number(_) => 3,
        Value::String(_) => 8,
        Value::Array(_) => 9,
        Value::Object(_) => 10,
    }
}

fn payload(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => {}
        Value::Bool(value) => out.push(u8::from(*value)),
        Value::Number(n) => match n.as_i64() {
            Some(n) => out.extend((n as i32).to_be_bytes()),
            None => out.extend((n.as_f64().unwrap_or_default() as f32).to_be_bytes()),
        },
        Value::String(s) => short_text(out, s),
        Value::Array(values) => {
            out.push(values.first().map_or(0, kind));
            out.extend((values.len() as i32).to_be_bytes());
            values.iter().for_each(|value| payload(out, value));
        }
        Value::Object(map) => {
            for (key, value) in map.iter().filter(|(_, value)| !value.is_null()) {
                out.push(kind(value));
                short_text(out, key);
                payload(out, value);
            }
            out.push(0);
        }
    }
}

/// Java's own UTF-8, which has no zero byte and splits what does not fit 16 bits.
fn short_text(out: &mut Vec<u8>, text: &str) {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        let start = bytes.len();
        if c == '\0' {
            bytes.extend([0xC0, 0x80]);
        } else if c as u32 > 0xFFFF {
            for unit in c.encode_utf16(&mut [0; 2]) {
                bytes.extend([
                    0xE0 | (*unit >> 12) as u8,
                    0x80 | (*unit >> 6 & 0x3F) as u8,
                    0x80 | (*unit & 0x3F) as u8,
                ]);
            }
        } else {
            bytes.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
        if bytes.len() > usize::from(u16::MAX) {
            bytes.truncate(start);
            break;
        }
    }
    out.extend((bytes.len() as u16).to_be_bytes());
    out.extend(bytes);
}

fn java_text(bytes: &[u8]) -> Option<String> {
    if let Ok(text) = std::str::from_utf8(bytes)
        && !text.contains('\0')
    {
        return Some(text.into());
    }
    let mut units = Vec::with_capacity(bytes.len());
    let mut rest = bytes.iter().map(|b| u16::from(*b));
    while let Some(a) = rest.next() {
        units.push(match a {
            0x01..=0x7F => a,
            0xC0..=0xDF => (a & 0x1F) << 6 | rest.next()? & 0x3F,
            0xE0..=0xEF => (a & 0x0F) << 12 | (rest.next()? & 0x3F) << 6 | rest.next()? & 0x3F,
            _ => return None,
        });
    }
    Some(String::from_utf16_lossy(&units))
}

/// Reads a message. Everything is `None` once it is too short or wrong.
pub struct Reader<'a>(pub &'a [u8]);

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Option<&[u8]> {
        let (head, tail) = self.0.split_at_checked(count)?;
        self.0 = tail;
        Some(head)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    pub fn byte(&mut self) -> Option<u8> {
        self.array().map(|[b]| b)
    }
    pub fn flag(&mut self) -> Option<bool> {
        self.byte().map(|b| b != 0)
    }
    pub fn int(&mut self) -> Option<i32> {
        self.array().map(i32::from_be_bytes)
    }
    pub fn double(&mut self) -> Option<f64> {
        self.array().map(f64::from_be_bytes)
    }
    pub fn number(&mut self) -> Option<u32> {
        let mut value = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.byte()?;
            value |= u32::from(byte & 0x7F) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    pub fn text(&mut self) -> Option<String> {
        let length = self.number()? as usize;
        String::from_utf8(self.take(length)?.into()).ok()
    }
    /// A list with its length in four bytes. Each item takes at least one.
    pub fn list<T>(&mut self, item: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let count = usize::try_from(self.int()?).ok()?;
        (count <= self.0.len()).then_some(())?;
        (0..count).map(|_| item(self)).collect()
    }
    pub fn nbt(&mut self) -> Option<Value> {
        let kind = self.byte()?;
        self.payload(kind, DEPTH)
    }
    fn short_text(&mut self) -> Option<String> {
        let length = u16::from_be_bytes(self.array()?);
        java_text(self.take(length.into())?)
    }
    fn payload(&mut self, kind: u8, depth: u8) -> Option<Value> {
        let float = |value: f64| Number::from_f64(value).map(Value::Number);
        Some(match kind {
            0 => Value::Null,
            1 => Value::Bool(self.flag()?),
            2 => i16::from_be_bytes(self.array()?).into(),
            3 => self.int()?.into(),
            4 => i64::from_be_bytes(self.array()?).into(),
            5 => float(f32::from_be_bytes(self.array()?).into())?,
            6 => float(self.double()?)?,
            8 => Value::String(self.short_text()?),
            7 | 9 | 11 | 12 => {
                let inner = match kind {
                    7 => 1,
                    9 => self.byte()?,
                    11 => 3,
                    _ => 4,
                };
                let count = usize::try_from(self.int()?).ok()?;
                (count == 0 || inner != 0 && count <= self.0.len()).then_some(())?;
                let depth = depth.checked_sub(1)?;
                let values = (0..count).map(|_| self.payload(inner, depth));
                Value::Array(values.collect::<Option<_>>()?)
            }
            10 => {
                let depth = depth.checked_sub(1)?;
                let mut map = Map::new();
                loop {
                    let kind = self.byte()?;
                    if kind == 0 {
                        break;
                    }
                    let key = self.short_text()?;
                    map.insert(key, self.payload(kind, depth)?);
                }
                Value::Object(map)
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn long_text_length() {
        let mut out = Vec::new();
        text(&mut out, &"x".repeat(300));
        assert_eq!((&out[..2], out.len()), (&[0xAC, 0x02][..], 302));
        assert_eq!(Reader(&out).text().unwrap().len(), 300);
    }

    #[test]
    fn nbt_both_ways() {
        let value = json!({
            "a": true, "b": -7, "c": 0.5, "d": "Süd 🏠\0", "e": ["x", "y"], "f": [], "g": {},
            "h": { "i": 16777215 },
        });
        let mut out = Vec::new();
        nbt(&mut out, &value);
        let mut reader = Reader(&out);
        assert_eq!(reader.nbt(), Some(value));
        assert!(reader.0.is_empty());
        let mut out = Vec::new();
        nbt(&mut out, &json!({ "n": 1, "gone": null }));
        assert_eq!(out, [10, 3, 0, 1, b'n', 0, 0, 0, 1, 0]);
        let mut out = Vec::new();
        short_text(&mut out, "🏠\0");
        assert_eq!(out, [0, 8, 0xED, 0xA0, 0xBC, 0xED, 0xBF, 0xA0, 0xC0, 0x80]);
    }

    #[test]
    fn broken_nbt_is_refused() {
        for bytes in [
            &[10][..],
            &[10, 3, 0, 1, b'n', 0, 0],
            &[9, 3, 0x7F, 0xFF, 0xFF, 0xFF],
            &[9, 0, 0, 0, 0, 5],
            &[8, 0, 9, b'x'],
            &[99],
        ] {
            assert_eq!(Reader(bytes).nbt(), None, "{bytes:?}");
        }
        assert_eq!(Reader(&[10, 10, 0, 0].repeat(40)).nbt(), None, "too deep");
        assert_eq!(Reader(&[0xFF; 9]).number(), None);
    }
}
