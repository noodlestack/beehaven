//! Pure-Rust Apache Guacamole wire protocol codec (`LEN.VAL,LEN.VAL;`).
//!
//! Reference: Apache Guacamole Protocol Specification (`apache/guacamole-server` & `apache/guacamole-client`).
//! Every element is prefixed by its Unicode character length (`chars().count()`), separated by `,`,
//! and terminated by `;`.

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::{AppError, AppResult};
use crate::models::GuacConnectRequest;

/// Maximum single instruction size (1 MiB) to prevent OOM from malformed peers.
pub const MAX_GUAC_INSTRUCTION_BYTES: usize = 1024 * 1024;

/// Encode a single Guacamole protocol instruction: `OPCODE,ARG1,ARG2,...;`
pub fn encode_instruction(opcode: &str, args: &[&str]) -> String {
    let mut out = String::new();
    push_element(&mut out, opcode);
    for arg in args {
        out.push(',');
        push_element(&mut out, arg);
    }
    out.push(';');
    out
}

fn push_element(out: &mut String, val: &str) {
    let char_len = val.chars().count();
    out.push_str(&char_len.to_string());
    out.push('.');
    out.push_str(val);
}

/// Parse a complete `;`-terminated Guacamole instruction into `(opcode, args)`.
pub fn parse_instruction(raw: &str) -> AppResult<(String, Vec<String>)> {
    let bytes = raw.as_bytes();
    let mut idx = 0usize;
    let mut elements = Vec::new();

    while idx < bytes.len() {
        // Parse decimal length prefix
        let len_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == len_start || idx >= bytes.len() || bytes[idx] != b'.' {
            return Err(AppError::user(
                "GUAC_PROTOCOL_PARSE",
                format!("Invalid Guacamole length prefix near byte {len_start}."),
            ));
        }
        let char_count: usize = raw[len_start..idx].parse().map_err(|_| {
            AppError::user("GUAC_PROTOCOL_PARSE", "Invalid Guacamole element length.")
        })?;
        idx += 1; // skip '.'

        // Advance `char_count` Unicode scalar values
        let val_start = idx;
        let mut seen = 0usize;
        for ch in raw[val_start..].chars() {
            if seen == char_count {
                break;
            }
            idx += ch.len_utf8();
            seen += 1;
        }
        if seen != char_count || idx >= bytes.len() {
            return Err(AppError::user(
                "GUAC_PROTOCOL_PARSE",
                "Truncated Guacamole instruction element.",
            ));
        }
        elements.push(raw[val_start..idx].to_string());

        match bytes[idx] {
            b',' => {
                idx += 1;
            }
            b';' => {
                break;
            }
            other => {
                return Err(AppError::user(
                    "GUAC_PROTOCOL_PARSE",
                    format!("Unexpected Guacamole delimiter byte 0x{other:02x}."),
                ));
            }
        }
    }

    if elements.is_empty() {
        return Err(AppError::user(
            "GUAC_PROTOCOL_PARSE",
            "Empty Guacamole instruction.",
        ));
    }
    let opcode = elements.remove(0);
    Ok((opcode, elements))
}

/// Read a single complete `;`-terminated Guacamole instruction from an async stream.
pub async fn read_instruction_from_stream<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> AppResult<String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];

    loop {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            return Err(AppError::user(
                "GUAC_STREAM_EOF",
                "guacd closed the connection before completing an instruction.",
            ));
        }
        buf.push(byte[0]);
        if buf.len() > MAX_GUAC_INSTRUCTION_BYTES {
            return Err(AppError::user(
                "GUAC_INSTRUCTION_TOO_LARGE",
                "guacd instruction exceeded 1 MiB safety limit.",
            ));
        }

        if byte[0] == b';' {
            // Confirm this ';' is a real terminator (not inside a length-prefixed payload)
            if let Ok(s) = std::str::from_utf8(&buf) {
                if parse_instruction(s).is_ok() {
                    return Ok(s.to_string());
                }
            }
        }
    }
}

/// Map `guacd`'s requested `args` parameter list to the ordered `connect` values.
pub fn build_connect_args(arg_names: &[String], req: &GuacConnectRequest) -> Vec<String> {
    let port_str = req.port.to_string();
    let width_str = req.width.unwrap_or(1280).to_string();
    let height_str = req.height.unwrap_or(800).to_string();
    let username = req.username.as_deref().unwrap_or("");
    let password = req.password.as_deref().unwrap_or("");

    arg_names
        .iter()
        .map(|name| {
            if name.starts_with("VERSION_") {
                name.clone()
            } else {
                match name.as_str() {
                    "hostname" => req.hostname.clone(),
                    "port" => port_str.clone(),
                    "username" => username.to_string(),
                    "password" => password.to_string(),
                    "width" => width_str.clone(),
                    "height" => height_str.clone(),
                    "dpi" => "96".to_string(),
                    "ignore-cert" => "true".to_string(),
                    "security" => "any".to_string(),
                    "color-depth" => "24".to_string(),
                    _ => String::new(),
                }
            }
        })
        .collect()
}

/// Generate a valid, self-contained Apache Guacamole `.guac` session recording showing an
/// animated sandbox preview sequence so users can test `Guacamole.SessionRecording` playback
/// in Beehaven even before spinning up Docker / `guacd`.
pub fn generate_sample_demo_recording() -> String {
    let mut s = String::new();
    // Frame 1 (t = 1000ms): Initialize 800x450 display with Beehaven dark slate backdrop
    s.push_str(&encode_instruction("size", &["0", "800", "450"]));
    s.push_str(&encode_instruction("rect", &["0", "0", "0", "800", "450"]));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "15", "23", "42", "255"],
    ));
    // Header bar (amber accent)
    s.push_str(&encode_instruction("rect", &["0", "0", "0", "800", "44"]));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "245", "158", "11", "255"],
    ));
    s.push_str(&encode_instruction("sync", &["1000"]));

    // Frame 2 (t = 2200ms): Left terminal card appears
    s.push_str(&encode_instruction(
        "rect",
        &["0", "32", "72", "356", "340"],
    ));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "30", "41", "59", "255"],
    ));
    s.push_str(&encode_instruction("rect", &["0", "48", "96", "240", "14"]));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "56", "189", "248", "255"],
    ));
    s.push_str(&encode_instruction("sync", &["2200"]));

    // Frame 3 (t = 3400ms): Right verification panel + green pass bars
    s.push_str(&encode_instruction(
        "rect",
        &["0", "412", "72", "356", "340"],
    ));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "30", "41", "59", "255"],
    ));
    s.push_str(&encode_instruction(
        "rect",
        &["0", "432", "100", "316", "28"],
    ));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "34", "197", "94", "255"],
    ));
    s.push_str(&encode_instruction("sync", &["3400"]));

    // Frame 4 (t = 4800ms): Second green verification bar + completion banner
    s.push_str(&encode_instruction(
        "rect",
        &["0", "432", "144", "280", "28"],
    ));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "34", "197", "94", "255"],
    ));
    s.push_str(&encode_instruction(
        "rect",
        &["0", "48", "132", "300", "14"],
    ));
    s.push_str(&encode_instruction(
        "cfill",
        &["12", "0", "226", "232", "240", "255"],
    ));
    s.push_str(&encode_instruction("sync", &["4800"]));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GuacProtocol;

    #[test]
    fn encodes_and_parses_guacamole_instructions_with_unicode() {
        let wire = encode_instruction("select", &["vnc"]);
        assert_eq!(wire, "6.select,3.vnc;");
        let (op, args) = parse_instruction(&wire).unwrap();
        assert_eq!(op, "select");
        assert_eq!(args, vec!["vnc"]);

        // Test embedded comma/semicolon & unicode length counting
        let tricky = encode_instruction("clipboard", &["a,b;c", "🐝hi"]);
        assert_eq!(tricky, "9.clipboard,5.a,b;c,3.🐝hi;");
        let (op2, args2) = parse_instruction(&tricky).unwrap();
        assert_eq!(op2, "clipboard");
        assert_eq!(args2, vec!["a,b;c", "🐝hi"]);
    }

    #[test]
    fn maps_guacd_args_and_generates_valid_demo_recording() {
        let req = GuacConnectRequest {
            protocol: GuacProtocol::Vnc,
            hostname: "127.0.0.1".into(),
            port: 5900,
            username: Some("agent".into()),
            password: Some("secret".into()),
            width: Some(1280),
            height: Some(720),
            guacd_host: None,
            guacd_port: None,
            record_session: true,
            label: None,
        };
        let mapped = build_connect_args(
            &[
                "VERSION_1_5_0".into(),
                "hostname".into(),
                "port".into(),
                "password".into(),
                "unknown".into(),
            ],
            &req,
        );
        assert_eq!(
            mapped,
            vec!["VERSION_1_5_0", "127.0.0.1", "5900", "secret", ""]
        );

        let demo = generate_sample_demo_recording();
        assert!(demo.contains("4.size,1.0,3.800,3.450;"));
        assert!(demo.contains("4.sync,4.4800;"));
    }
}
