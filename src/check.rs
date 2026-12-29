//! 解析使用者輸入的位址，並測試 TCP 連不連得到。

use std::fmt;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

// Windows 遇到 port 被拒絕時會自己重試約 2 秒才回報，逾時設太短會把「被拒絕」誤判成「逾時」。
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub enum Outcome {
    Open(Duration),
    Refused,
    TimedOut,
    Failed(io::Error),
}

impl Outcome {
    pub fn is_open(&self) -> bool {
        matches!(self, Outcome::Open(_))
    }

    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Open(_) => "通",
            Outcome::Refused => "被拒絕",
            Outcome::TimedOut => "逾時",
            Outcome::Failed(_) => "失敗",
        }
    }
}

/// 結果的補充說明。
impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Open(elapsed) => write!(f, "{} ms", elapsed.as_millis()),
            Outcome::Refused => {
                write!(f, "主機有回應，但這個連接埠沒有服務在聽，或被防火牆擋掉")
            }
            Outcome::TimedOut => write!(
                f,
                "{} 秒沒回應，可能是防火牆擋住、位址打錯或主機沒開",
                TIMEOUT.as_secs()
            ),
            Outcome::Failed(e) => write!(f, "{e}"),
        }
    }
}

/// 對其中一個位址的測試結果。
#[derive(Debug)]
pub struct Attempt {
    pub address: SocketAddr,
    pub outcome: Outcome,
}

/// 主機名稱先查 DNS，再逐一測查到的位址，有一個通就停。
/// 查不到名稱時回傳 `Err`。
pub fn check(host: &str, port: u16) -> io::Result<Vec<Attempt>> {
    let mut attempts = Vec::new();
    for address in (host, port).to_socket_addrs()? {
        let outcome = probe(address);
        let is_open = outcome.is_open();
        attempts.push(Attempt { address, outcome });
        if is_open {
            break;
        }
    }
    Ok(attempts)
}

fn probe(target: SocketAddr) -> Outcome {
    let start = Instant::now();
    match TcpStream::connect_timeout(&target, TIMEOUT) {
        Ok(_) => Outcome::Open(start.elapsed()),
        Err(e) => match e.kind() {
            ErrorKind::ConnectionRefused => Outcome::Refused,
            ErrorKind::TimedOut => Outcome::TimedOut,
            _ => Outcome::Failed(e),
        },
    }
}

/// 接受 IP 或主機名稱，後面都可以加 `:port`。
pub fn parse_address(text: &str) -> Option<(String, Option<u16>)> {
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Some((ip.to_string(), None));
    }
    if let Ok(address) = text.parse::<SocketAddr>() {
        return (address.port() != 0).then(|| (address.ip().to_string(), Some(address.port())));
    }
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, Some(parse_port(port)?)),
        None => (text, None),
    };
    is_host_name(host).then(|| (host.to_string(), port))
}

pub fn parse_port(text: &str) -> Option<u16> {
    text.parse().ok().filter(|port| *port != 0)
}

/// 最後一段全是數字的當成打錯的 IP（例如 10.0.0.999），不拿去查 DNS。
fn is_host_name(text: &str) -> bool {
    let valid = text.split('.').all(|label| {
        !label.is_empty()
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    let ends_with_number = text
        .rsplit('.')
        .next()
        .is_some_and(|label| label.chars().all(|c| c.is_ascii_digit()));
    valid && !ends_with_number
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn address(host: &str, port: Option<u16>) -> Option<(String, Option<u16>)> {
        Some((host.to_string(), port))
    }

    #[test]
    fn parses_ip_with_and_without_port() {
        assert_eq!(parse_address("10.0.0.12"), address("10.0.0.12", None));
        assert_eq!(
            parse_address("10.0.0.12:1500"),
            address("10.0.0.12", Some(1500))
        );
        assert_eq!(parse_address("::1"), address("::1", None));
        assert_eq!(parse_address("[::1]:1500"), address("::1", Some(1500)));
    }

    #[test]
    fn parses_host_name_with_and_without_port() {
        let host = "my-db.abc123.ap-northeast-1.rds.amazonaws.com";
        assert_eq!(parse_address(host), address(host, None));
        assert_eq!(
            parse_address(&format!("{host}:1500")),
            address(host, Some(1500))
        );
        assert_eq!(parse_address("DB01"), address("DB01", None));
    }

    #[test]
    fn rejects_malformed_addresses() {
        for text in [
            "",
            "10.0.0",
            "10.0.0.256",
            "10.0.0.12:",
            "10.0.0.12:0",
            "10.0.0.12:70000",
            "db..example.com",
            "db.example.com:",
            "db.example.com:0",
            "db01\\SQL2019",
            "http://db.example.com",
        ] {
            assert_eq!(parse_address(text), None, "{text:?}");
        }
    }

    #[test]
    fn rejects_out_of_range_ports() {
        assert_eq!(parse_port("22"), Some(22));
        for text in ["", "0", "65536", "-1", "ssh"] {
            assert_eq!(parse_port(text), None, "{text:?}");
        }
    }

    #[test]
    fn reports_open_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let attempts = check("127.0.0.1", port).unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].outcome.is_open(), "{attempts:?}");
    }

    #[test]
    fn reports_closed_port_as_refused() {
        // 先借一個 port 再放掉，確保沒有人在聽。
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let attempts = check("127.0.0.1", port).unwrap();
        assert!(
            matches!(attempts[0].outcome, Outcome::Refused),
            "{attempts:?}"
        );
    }
}
