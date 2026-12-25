//! `pbbp2` 最小 protobuf wire 编解码（字段号与类型按官方 `lark-oapi` `pbbp2.proto` 核对）：
//! `Header { 1: key(string), 2: value(string) }`
//! `Frame { 1: SeqID(uint64), 2: LogID(uint64), 3: service(int32), 4: method(int32), 5: headers(repeated Header), 6: payload_encoding(string), 7: payload_type(string), 8: payload(bytes), 9: LogIDNew(string) }`
//!
//! 解码器做完整边界与 wire type 校验（支持 0/1/2/5，跳过未知字段，拒绝 group/非法 tag），畸形包返回 Err 不 panic。

pub(crate) const METHOD_CONTROL: i32 = 0;
pub(crate) const METHOD_DATA: i32 = 1;
const MAX_FRAME_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<Header>,
    pub payload_encoding: String,
    pub payload_type: String,
    pub payload: Vec<u8>,
    pub log_id_new: String,
}

impl Frame {
    pub(crate) fn header(&self, key: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.key == key).map(|h| h.value.as_str())
    }
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(((v & 0x7f) as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn write_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    write_varint(out, ((field as u64) << 3) | wire as u64);
}

fn write_len_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    write_tag(out, field, 2);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn encode_header(h: &Header) -> Vec<u8> {
    let mut out = Vec::with_capacity(h.key.len() + h.value.len() + 8);
    write_len_field(&mut out, 1, h.key.as_bytes());
    write_len_field(&mut out, 2, h.value.as_bytes());
    out
}

pub(crate) fn encode_frame(f: &Frame) -> Vec<u8> {
    let mut out = Vec::with_capacity(f.payload.len() + f.headers.len() * 16 + 32);
    write_tag(&mut out, 1, 0);
    write_varint(&mut out, f.seq_id);
    write_tag(&mut out, 2, 0);
    write_varint(&mut out, f.log_id);
    write_tag(&mut out, 3, 0);
    write_varint(&mut out, (f.service as i64) as u64);
    write_tag(&mut out, 4, 0);
    write_varint(&mut out, (f.method as i64) as u64);
    for h in &f.headers {
        let sub = encode_header(h);
        write_len_field(&mut out, 5, &sub);
    }
    if !f.payload_encoding.is_empty() {
        write_len_field(&mut out, 6, f.payload_encoding.as_bytes());
    }
    if !f.payload_type.is_empty() {
        write_len_field(&mut out, 7, f.payload_type.as_bytes());
    }
    if !f.payload.is_empty() {
        write_len_field(&mut out, 8, &f.payload);
    }
    if !f.log_id_new.is_empty() {
        write_len_field(&mut out, 9, f.log_id_new.as_bytes());
    }
    out
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        if shift == 63 && (b & 0x7e) != 0 {
            return Err("varint 溢出".to_string());
        }
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }
    Err("varint 截断或超长".to_string())
}

fn read_len_slice<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = read_varint(buf, pos)? as usize;
    let end = pos.checked_add(len).ok_or_else(|| "长度溢出".to_string())?;
    if end > buf.len() {
        return Err("长度字段越界".to_string());
    }
    let s = &buf[*pos..end];
    *pos = end;
    Ok(s)
}

fn skip_field(wire: u8, buf: &[u8], pos: &mut usize) -> Result<(), String> {
    match wire {
        0 => {
            let _ = read_varint(buf, pos)?;
        }
        1 => {
            if *pos + 8 > buf.len() {
                return Err("fixed64 越界".to_string());
            }
            *pos += 8;
        }
        2 => {
            let _ = read_len_slice(buf, pos)?;
        }
        5 => {
            if *pos + 4 > buf.len() {
                return Err("fixed32 越界".to_string());
            }
            *pos += 4;
        }
        _ => return Err(format!("不支持的 wire type：{wire}")),
    }
    Ok(())
}

fn decode_header(buf: &[u8]) -> Result<Header, String> {
    let mut pos = 0usize;
    let mut h = Header { key: String::new(), value: String::new() };
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        if field == 0 {
            return Err("field number 0 非法".to_string());
        }
        match (field, wire) {
            (1, 2) => h.key = String::from_utf8_lossy(read_len_slice(buf, &mut pos)?).into_owned(),
            (2, 2) => h.value = String::from_utf8_lossy(read_len_slice(buf, &mut pos)?).into_owned(),
            _ => skip_field(wire, buf, &mut pos)?,
        }
    }
    Ok(h)
}

pub(crate) fn decode_frame(buf: &[u8]) -> Result<Frame, String> {
    if buf.len() > MAX_FRAME_BYTES {
        return Err("帧超过 10MB 上限".to_string());
    }
    let mut pos = 0usize;
    let mut f = Frame::default();
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        if field == 0 {
            return Err("field number 0 非法".to_string());
        }
        match (field, wire) {
            (1, 0) => f.seq_id = read_varint(buf, &mut pos)?,
            (2, 0) => f.log_id = read_varint(buf, &mut pos)?,
            (3, 0) => f.service = read_varint(buf, &mut pos)? as i32,
            (4, 0) => f.method = read_varint(buf, &mut pos)? as i32,
            (5, 2) => f.headers.push(decode_header(read_len_slice(buf, &mut pos)?)?),
            (6, 2) => f.payload_encoding = String::from_utf8_lossy(read_len_slice(buf, &mut pos)?).into_owned(),
            (7, 2) => f.payload_type = String::from_utf8_lossy(read_len_slice(buf, &mut pos)?).into_owned(),
            (8, 2) => f.payload = read_len_slice(buf, &mut pos)?.to_vec(),
            (9, 2) => f.log_id_new = String::from_utf8_lossy(read_len_slice(buf, &mut pos)?).into_owned(),
            // 已知字段号但 wire type 不匹配 → 按通用 wire type 跳过（protobuf 容错惯例）
            _ => skip_field(wire, buf, &mut pos)?,
        }
    }
    Ok(f)
}

pub(crate) fn build_ping_frame(service_id: i32) -> Frame {
    Frame {
        seq_id: 0,
        log_id: 0,
        service: service_id,
        method: METHOD_CONTROL,
        headers: vec![Header { key: "type".into(), value: "ping".into() }],
        payload_encoding: String::new(),
        payload_type: String::new(),
        payload: Vec::new(),
        log_id_new: String::new(),
    }
}

/// 官方 ACK 帧：克隆入帧字段与 headers，追加 `biz_rt` 耗时 header，`payload` 为 `{"code":...}`（可选 `data` base64 字符串）。
pub(crate) fn build_ack_frame(incoming: &Frame, code: u32, biz_rt_ms: u64, toast_json: Option<&str>) -> Frame {
    let mut out = incoming.clone();
    out.headers.push(Header { key: "biz_rt".into(), value: biz_rt_ms.to_string() });
    let body = match toast_json {
        Some(toast) if !toast.is_empty() => {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(toast.as_bytes());
            serde_json::json!({ "code": code, "data": b64 }).to_string()
        }
        _ => serde_json::json!({ "code": code }).to_string(),
    };
    out.payload = body.into_bytes();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_hex(h: &str) -> Vec<u8> {
        (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
    }

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    // 以下三个黄金字节串由官方 lark-oapi 1.10.0 `pbbp2_pb2.Frame.SerializeToString()` 实际生成
    const OFFICIAL_PING_HEX: &str = "08001000182a20002a0c0a0474797065120470696e67";
    const OFFICIAL_INC_HEX: &str = "08e90710d20f182a20012a0d0a047479706512056576656e742a1b0a0a6d6573736167655f6964120d6672616d652d6d73672d3030312a080a0373756d1201312a080a037365711201302a150a0874726163655f6964120974726163652d61626332046a736f6e3a106170706c69636174696f6e2f6a736f6e42137b2268656c6c6f223a2022e4b896e7958c227d";
    const OFFICIAL_ACK_HEX: &str = "08e90710d20f182a20012a0d0a047479706512056576656e742a1b0a0a6d6573736167655f6964120d6672616d652d6d73672d3030312a080a0373756d1201312a080a037365711201302a150a0874726163655f6964120974726163652d6162632a0b0a0662697a5f727412013332046a736f6e3a106170706c69636174696f6e2f6a736f6e420c7b22636f6465223a3230307d";

    #[test]
    fn encode_matches_official_serialize_tostring_byte_for_byte() {
        let ping = build_ping_frame(42);
        assert_eq!(to_hex(&encode_frame(&ping)), OFFICIAL_PING_HEX, "ping wire bytes must equal official SerializeToString");

        let inc_bytes = from_hex(OFFICIAL_INC_HEX);
        let decoded = decode_frame(&inc_bytes).unwrap();
        assert_eq!(decoded.seq_id, 1001);
        assert_eq!(decoded.log_id, 2002);
        assert_eq!(decoded.method, METHOD_DATA);
        assert_eq!(decoded.header("type"), Some("event"));
        assert_eq!(decoded.header("message_id"), Some("frame-msg-001"));
        assert_eq!(std::str::from_utf8(&decoded.payload).unwrap(), "{\"hello\": \"世界\"}");
        assert_eq!(encode_frame(&decoded), inc_bytes, "re-encode of decoded inbound frame identical");

        let ack = build_ack_frame(&decoded, 200, 3, None);
        assert_eq!(to_hex(&encode_frame(&ack)), OFFICIAL_ACK_HEX, "ACK wire bytes must equal official ACK bytes");
    }

    #[test]
    fn ack_with_toast_uses_base64_data_and_unknown_fields_are_skipped() {
        let f = build_ping_frame(7);
        let ack = build_ack_frame(&f, 200, 1, Some(r#"{"toast":{"type":"info","content":"ok"}}"#));
        let decoded = decode_frame(&encode_frame(&ack)).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&decoded.payload).unwrap();
        assert_eq!(v["code"], 200);
        let b64 = v["data"].as_str().unwrap();
        use base64::Engine;
        let plain = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        assert!(String::from_utf8_lossy(&plain).contains("ok"));

        // 追加未知字段 wire 0、wire 5、wire 1、wire 2 均应跳过不报错
        // 构造未知 field 15：varint、fixed32、bytes 三种 wire type 混合都应跳过
        let mut raw2 = encode_frame(&f);
        raw2.extend_from_slice(&[0x78, 0x2a]); // field 15 varint 42
        raw2.extend_from_slice(&[0x7d, 9, 9, 9, 9]); // field 15 fixed32
        raw2.extend_from_slice(&[0x7a, 3, 1, 2, 3]); // field 15 bytes
        let d2 = decode_frame(&raw2).unwrap();
        assert_eq!(d2.service, 7);
    }

    #[test]
    fn malformed_frames_never_panic() {
        for seed in 0..500u32 {
            let len = (seed % 64) as usize;
            let bytes: Vec<u8> = (0..len).map(|i| ((i * 37 + seed as usize * 13) & 0xff) as u8).collect();
            let _ = decode_frame(&bytes);
        }
        // 截断官方帧所有前缀长度都不能 panic
        let full = from_hex(OFFICIAL_INC_HEX);
        for cut in 0..full.len() {
            let _ = decode_frame(&full[..cut]);
        }
    }
}
