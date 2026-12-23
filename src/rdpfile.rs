//! 匯入 `.rdp` 檔。檔內的密碼不匯入。

use crate::model::{Connection, DEFAULT_PORT, parse_address};

fn decode(bytes: &[u8]) -> String {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub fn parse(bytes: &[u8], name: &str) -> Result<Connection, String> {
    let mut c = Connection { name: name.into(), ..Default::default() };
    let mut port = None;
    let mut domain = String::new();
    let mut use_gateway = true;
    for line in decode(bytes).lines() {
        let mut parts = line.trim().splitn(3, ':');
        let (Some(key), Some(_), Some(v)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        match key.to_lowercase().as_str() {
            "full address" => (c.host, c.port) = parse_address(v)?,
            "server port" => port = v.parse().ok(),
            "username" => c.username = v.into(),
            "domain" => domain = v.into(),
            "screen mode id" => c.fit_window = v != "1",
            "desktopwidth" => c.width = v.parse().unwrap_or(c.width),
            "desktopheight" => c.height = v.parse().unwrap_or(c.height),
            "redirectclipboard" => c.clipboard = v == "1",
            "administrative session" => c.admin = v == "1",
            "gatewayhostname" => c.gateway = v.into(),
            "gatewayusagemethod" => use_gateway = v != "0" && v != "4",
            "audiomode" => c.sound = v == "0",
            _ => {}
        }
    }
    // 位址中明確寫出的連接埠優先
    if let Some(p) = port
        && c.port == DEFAULT_PORT
    {
        c.port = p;
    }
    if !domain.is_empty() && !c.username.is_empty() && !c.username.contains(['\\', '@']) {
        c.username = format!("{domain}\\{}", c.username);
    }
    if !use_gateway {
        c.gateway.clear();
    }
    c.normalize()?;
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_utf16_and_utf8() {
        let text = "full address:s:[fe80::1]:3390\r\nusername:s:王\r\ndomain:s:CORP\r\nscreen mode id:i:1\r\n\
                    desktopwidth:i:1280\r\ndesktopheight:i:720\r\naudiomode:i:2\r\nredirectclipboard:i:0\r\n";
        let utf16: Vec<u8> =
            std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        for bytes in [utf16.as_slice(), text.as_bytes()] {
            let c = parse(bytes, "測試").unwrap();
            assert_eq!((c.host.as_str(), c.port, c.width, c.height), ("fe80::1", 3390, 1280, 720));
            assert_eq!(c.username, "CORP\\王");
            assert!(!c.fit_window && !c.sound && !c.clipboard);
        }
    }

    #[test]
    fn server_port_and_missing_host() {
        assert_eq!(parse(b"full address:s:srv\nserver port:i:4000\n", "x").unwrap().port, 4000);
        assert!(parse(b"username:s:bob\n", "x").is_err());
    }
}
