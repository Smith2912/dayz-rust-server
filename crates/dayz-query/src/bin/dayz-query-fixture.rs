use dayz_query::{MAX_DATAGRAM, Reply, decode_info_request, decode_reply};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
};

const MAX_INPUT: usize = 1024 * 1024;
const TARGET_VERSION: &str = "1.30.164446";

#[derive(Deserialize)]
struct Capture {
    result: ResultRecord,
}
#[derive(Deserialize)]
struct ResultRecord {
    peer: SocketAddr,
    local: SocketAddr,
    elapsed_ms: u64,
    exchanges: Vec<Exchange>,
}
#[derive(Clone, Deserialize)]
struct Exchange {
    request_hex: String,
    response_hex: String,
}

fn decode_hex(value: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if value.len() % 2 != 0 || value.len() / 2 > MAX_DATAGRAM {
        return Err("hex field has invalid length".into());
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().chunks_exact(2) {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        let high = digit(pair[0]).ok_or("invalid hex digit")?;
        let low = digit(pair[1]).ok_or("invalid hex digit")?;
        bytes.push(high << 4 | low);
    }
    Ok(bytes)
}

fn validate(capture: Capture) -> Result<(Vec<u8>, SocketAddr, SocketAddr, usize), Box<dyn Error>> {
    let result = capture.result;
    if !result.peer.ip().is_loopback()
        || !result.local.ip().is_loopback()
        || result.peer.port() == 0
        || result.local.port() == 0
        || result.peer.is_ipv4() != result.local.is_ipv4()
    {
        return Err("peer/local endpoints must be nonzero same-family loopback addresses".into());
    }
    if result.elapsed_ms > 5000 || !(1..=3).contains(&result.exchanges.len()) {
        return Err("elapsed time or exchange count is outside probe bounds".into());
    }
    let mut challenge = None;
    let count = result.exchanges.len();
    let mut final_info = None;
    for (index, exchange) in result.exchanges.into_iter().enumerate() {
        let request = decode_hex(&exchange.request_hex)?;
        let response = decode_hex(&exchange.response_hex)?;
        if request.len() > MAX_DATAGRAM || response.len() > MAX_DATAGRAM {
            return Err("datagram exceeds maximum size".into());
        }
        if decode_info_request(&request)? != challenge {
            return Err("request challenge progression is invalid".into());
        }
        match decode_reply(&response)? {
            Reply::Challenge(value) if index + 1 < count && index < 2 => challenge = Some(value),
            Reply::Info(info) if index + 1 == count => final_info = Some((response, *info)),
            _ => return Err("reply sequence is invalid".into()),
        }
    }
    let (bytes, info) = final_info.ok_or("capture has no final INFO reply")?;
    if !info.version.split('.').take(3).eq(["1", "30", "164446"])
        || !info.map.eq_ignore_ascii_case("chernarusplus")
    {
        return Err("final wire INFO does not match the pinned base version and map".into());
    }
    Ok((bytes, result.peer, result.local, count))
}

fn export(input: &Path, output: &Path) -> Result<String, Box<dyn Error>> {
    let mut source = Vec::new();
    fs::File::open(input)?
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut source)?;
    if source.len() > MAX_INPUT {
        return Err("input exceeds 1 MiB".into());
    }
    let capture: Capture = serde_json::from_slice(&source)?;
    let (bytes, peer, local, exchanges) = validate(capture)?;
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    destination.write_all(&bytes)?;
    destination.sync_all()?;
    let source_hash = format!("{:x}", Sha256::digest(&source));
    let output_hash = format!("{:x}", Sha256::digest(&bytes));
    Ok(format!(
        "input_sha256={source_hash} input_bytes={} output_sha256={output_hash} output_bytes={} peer={peer} local={local} exchanges={exchanges} base_version={TARGET_VERSION} limitation=offline consistency only; capture provenance/process binding require external review",
        source.len(),
        bytes.len()
    ))
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let Some(input) = args.next() else {
        println!("usage: dayz-query-fixture <captured-probe.json> <new-private-info.bin>");
        return Ok(());
    };
    if input == "--help" || input == "-h" {
        println!("usage: dayz-query-fixture <captured-probe.json> <new-private-info.bin>");
        return Ok(());
    }
    let Some(output) = args.next() else {
        return Err(
            "usage: dayz-query-fixture <captured-probe.json> <new-private-info.bin>".into(),
        );
    };
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let input = PathBuf::from(input);
    let output = PathBuf::from(output);
    println!("{}", export(&input, &output)?);
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dayz-query-fixture: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_query::{Extra, Info, Reply, encode_reply, info_request};
    use std::sync::atomic::{AtomicU64, Ordering};

    // Preserve generated test evidence in a fresh owned directory. Never touch
    // an existing OS-temp pathname or delete a file to make a test pass.
    fn case() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../local/n196-fixture-tests");
        fs::create_dir_all(&root).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = root.join(format!(
            "{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        path
    }
    fn write_new(path: &Path, bytes: &[u8]) {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    fn captured_json(capture: &Capture) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"result": {
            "peer":capture.result.peer, "local":capture.result.local,
            "elapsed_ms":capture.result.elapsed_ms,
            "exchanges":capture.result.exchanges.iter().map(|e|
                serde_json::json!({"request_hex":e.request_hex,"response_hex":e.response_hex})
            ).collect::<Vec<_>>()
        }}))
        .unwrap()
    }

    fn info_bytes() -> Vec<u8> {
        encode_reply(&Reply::Info(Box::new(Info {
            protocol: 1,
            name: "synthetic fixture".into(),
            map: "chernarusplus".into(),
            folder: "dayz".into(),
            game: "DayZ".into(),
            app_id: 221,
            players: 0,
            max_players: 60,
            bots: 0,
            server_type: b'd',
            environment: b'w',
            password_protected: false,
            secure: true,
            version: TARGET_VERSION.into(),
            extra: Some(Extra::default()),
        })))
        .unwrap()
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn capture(challenge: bool) -> Capture {
        let info = info_bytes();
        let exchanges = if challenge {
            vec![
                Exchange {
                    request_hex: hex(&info_request(None)),
                    response_hex: hex(&[b"\xff\xff\xff\xffA".as_slice(), &[1, 2, 3, 4]].concat()),
                },
                Exchange {
                    request_hex: hex(&info_request(Some([1, 2, 3, 4]))),
                    response_hex: hex(&info),
                },
            ]
        } else {
            vec![Exchange {
                request_hex: hex(&info_request(None)),
                response_hex: hex(&info),
            }]
        };
        Capture {
            result: ResultRecord {
                peer: "127.0.0.1:27016".parse().unwrap(),
                local: "127.0.0.1:51000".parse().unwrap(),
                elapsed_ms: 42,
                exchanges,
            },
        }
    }
    #[test]
    fn preserves_exact_final_wire_bytes_and_challenge_progression() {
        assert_eq!(validate(capture(true)).unwrap().0, info_bytes());
    }
    #[test]
    fn rejects_invalid_capture_shapes_before_publication() {
        let mut bad = capture(false);
        bad.result.peer = "192.0.2.1:27016".parse().unwrap();
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.elapsed_ms = 5001;
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.exchanges[0].response_hex = "ff".into();
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.exchanges[0].request_hex = "00".into();
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.exchanges[0].response_hex = hex(b"noInfo");
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.exchanges[0].response_hex = hex(b"\xfe\xff\xff\xff\x49");
        assert!(validate(bad).is_err());
        let mut bad = capture(false);
        bad.result.exchanges.push(bad.result.exchanges[0].clone());
        assert!(validate(bad).is_err());
    }
    #[test]
    fn input_limit_is_checked_before_json_decode() {
        let root = case();
        let input = root.join("oversized.json");
        let output = root.join("output.bin");
        write_new(&input, &vec![b' '; MAX_INPUT + 1]);
        assert_eq!(
            export(&input, &output).unwrap_err().to_string(),
            "input exceeds 1 MiB"
        );
        assert!(!output.exists());
    }
    #[test]
    fn invalid_capture_does_not_publish_output() {
        let root = case();
        let input = root.join("foreign.json");
        let output = root.join("output.bin");
        let mut bad = capture(false);
        bad.result.peer = "192.0.2.1:27016".parse().unwrap();
        write_new(&input, &captured_json(&bad));
        assert!(export(&input, &output).is_err());
        assert!(!output.exists());
    }
    #[test]
    fn create_new_does_not_overwrite_destination() {
        let root = case();
        let input = root.join("valid.json");
        let output = root.join("existing.bin");
        write_new(&input, &captured_json(&capture(true)));
        write_new(&output, b"preserve");
        assert!(export(&input, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"preserve");
    }
    #[test]
    fn actual_export_preserves_wire_bytes_and_accepts_target_base_version() {
        for (version, map) in [
            (TARGET_VERSION, "chernarusplus"),
            ("1.30.164446.90", "ChernarusPlus"),
        ] {
            let root = case();
            let input = root.join("valid.json");
            let output = root.join("new.bin");
            let mut sample = capture(true);
            let Reply::Info(mut info) = decode_reply(&info_bytes()).unwrap() else {
                panic!("fixture INFO")
            };
            info.version = version.into();
            info.map = map.into();
            let wire = encode_reply(&Reply::Info(info)).unwrap();
            sample.result.exchanges.last_mut().unwrap().response_hex = hex(&wire);
            write_new(&input, &captured_json(&sample));
            let receipt = export(&input, &output).unwrap();
            assert_eq!(fs::read(output).unwrap(), wire);
            assert!(receipt.contains("capture provenance/process binding require external review"));
            assert!(!receipt.contains("synthetic fixture"));
        }
    }
    #[test]
    fn foreign_wire_build_fails_before_output_creation() {
        let root = case();
        let input = root.join("old-build.json");
        let output = root.join("new.bin");
        let mut sample = capture(false);
        let Reply::Info(mut info) = decode_reply(&info_bytes()).unwrap() else {
            panic!("fixture INFO")
        };
        info.version = "1.30.164200".into();
        sample.result.exchanges[0].response_hex = hex(&encode_reply(&Reply::Info(info)).unwrap());
        write_new(&input, &captured_json(&sample));
        assert!(export(&input, &output).is_err());
        assert!(!output.exists());
    }
}
