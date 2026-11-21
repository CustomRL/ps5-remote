//! Just enough of the protobuf wire format for the few messages from chiaki-ng's
//! lib/protobuf/takion.proto that we use. Hand-rolled so the build needs no protoc.

pub fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn field_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    varint(out, (field as u64) << 3);
    varint(out, v);
}

pub fn field_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    varint(out, (field as u64) << 3 | 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

#[derive(Debug, PartialEq)]
pub enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    /// fixed32/fixed64 (floats and doubles in takion.proto); we never read them.
    Fixed,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos)?;
        *pos += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return Some(v);
        }
    }
    None
}

/// Top-level fields of one message, in order. None if the bytes are malformed.
pub fn parse(buf: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
    let mut fields = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let key = read_varint(buf, &mut pos)?;
        let value = match key & 7 {
            0 => Value::Varint(read_varint(buf, &mut pos)?),
            2 => {
                let len = read_varint(buf, &mut pos)? as usize;
                let v = buf.get(pos..pos.checked_add(len)?)?;
                pos += len;
                Value::Bytes(v)
            }
            1 => {
                pos += 8;
                Value::Fixed
            }
            5 => {
                pos += 4;
                Value::Fixed
            }
            _ => return None,
        };
        fields.push(((key >> 3) as u32, value));
    }
    (pos == buf.len()).then_some(fields)
}

pub fn get_varint(fields: &[(u32, Value)], field: u32) -> Option<u64> {
    fields.iter().find_map(|(f, v)| match v {
        Value::Varint(x) if *f == field => Some(*x),
        _ => None,
    })
}

pub fn get_bytes<'a>(fields: &[(u32, Value<'a>)], field: u32) -> Option<&'a [u8]> {
    fields.iter().find_map(|(f, v)| match v {
        Value::Bytes(x) if *f == field => Some(*x),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut inner = Vec::new();
        field_bytes(&mut inner, 1, b"Client Disconnecting");
        let mut msg = Vec::new();
        field_varint(&mut msg, 1, 8);
        field_varint(&mut msg, 2, 300);
        field_bytes(&mut msg, 10, &inner);
        assert_eq!(&msg[..5], &[0x08, 0x08, 0x10, 0xac, 0x02]);

        let fields = parse(&msg).unwrap();
        assert_eq!(get_varint(&fields, 1), Some(8));
        assert_eq!(get_varint(&fields, 2), Some(300));
        let inner = parse(get_bytes(&fields, 10).unwrap()).unwrap();
        assert_eq!(get_bytes(&inner, 1), Some(&b"Client Disconnecting"[..]));
        assert!(parse(&[0x0a, 0x05, 0x01]).is_none()); // length runs past the end
    }
}
