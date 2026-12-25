//! `read_image` against the harness's own: `golden/agent/read_image.json`, and the pictures a
//! model request takes from the store.

use std::fs;
use std::sync::Arc;

use base64::Engine;
use sha2::{Digest, Sha256};
use ubume_agent::event::NewEvent;
use ubume_agent::fs::Observations;
use ubume_agent::message::ContentBlock;
use ubume_agent::model::ImageSource;
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode, SandboxPolicy};
use ubume_agent::tool::{
    EventLog, SessionContext, SpillStore, Tool, ToolCall, ToolError, ToolOutput, schema,
};
use ubume_agent::tools::read_image::{StoredImages, read_image_tool};
use ubume_core::env::{Env, Platform};
use ubume_core::{CancelToken, Host};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

struct Nobody;

impl Approver for Nobody {
    fn request(
        &self,
        _session_id: &str,
        _tool: &str,
        _call_id: &str,
        _reason: Option<&str>,
        _cancel: &CancelToken,
    ) -> ApprovalOutcome {
        panic!("reading a picture asks for nothing")
    }
}

impl EventLog for Nobody {
    fn append(&self, _event: NewEvent) -> Result<u64, String> {
        Ok(0)
    }
}

impl SpillStore for Nobody {
    fn save(&self, _session: &str, _name: &str, _content: &str) -> Result<String, String> {
        panic!("a picture is never spilled")
    }
}

/// A workspace, a harness home and a session in them.
struct Place {
    _folder: tempfile::TempDir,
    home: String,
    session: SessionContext,
}

impl Place {
    fn new(vision: bool) -> Place {
        let folder = tempfile::tempdir().unwrap();
        let root = ubume_agent::fs::real_path(folder.path().to_str().unwrap()).unwrap();
        let host = Host::current();
        let ws = host.join(&[&root, "ws"]);
        let home = host.join(&[&root, "home"]);
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&home).unwrap();
        let env = Env::from_pairs(
            Platform::current(),
            [("UBUME_DSH_MODEL", "local-model")]
                .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        let session = SessionContext {
            id: "s".into(),
            host: Host::new(Platform::current(), env, &home, &ws),
            cwd: ws.clone(),
            policy: SandboxPolicy {
                mode: SandboxMode::from_id("read-only").unwrap(),
                workspace_root: ws.clone(),
            },
            observations: Observations::default(),
            vision,
            approver: Arc::new(Nobody),
            log: Arc::new(Nobody),
            spill: Arc::new(Nobody),
        };
        Place {
            _folder: folder,
            home,
            session,
        }
    }

    fn path(&self, name: &str) -> String {
        self.session.host.join(&[&self.session.cwd, name])
    }

    fn call(&self, tool: &dyn Tool, arguments: &Value) -> Result<ToolOutput, ToolError> {
        let violations = schema::violations(&tool.schema().parameters, arguments, "");
        assert!(violations.is_empty(), "{violations:?}");
        let cancel = CancelToken::new();
        tool.execute(
            arguments.as_object().unwrap(),
            &ToolCall {
                id: "c1",
                session: &self.session,
                cancel: &cancel,
            },
        )
    }

    fn read(&self, path: &str) -> Result<ToolOutput, ToolError> {
        let tool = read_image_tool(self.home.clone());
        self.call(tool.as_ref(), &json!({ "file_path": path }))
    }
}

fn file_bytes(file: &serde_json::Value) -> Vec<u8> {
    let mut data = base64::engine::general_purpose::STANDARD
        .decode(file["base64"].as_str().unwrap())
        .unwrap();
    data.resize(data.len() + file["zeros"].as_u64().unwrap() as usize, 0);
    data
}

fn attachment_of(output: &ToolOutput) -> Option<serde_json::Value> {
    output.content.iter().find_map(|block| match block {
        ContentBlock::Image { attachment } => {
            Some(serde_json::from_str(&ubume_json::stringify(attachment)).unwrap())
        }
        _ => None,
    })
}

/// An encoder's own size and hash, left out of a picture that had to be encoded again.
fn without_encoder_facts(text: &str, attachment: &mut serde_json::Value) -> String {
    let bytes = attachment["bytes"].as_u64().unwrap();
    let map = attachment.as_object_mut().unwrap();
    map.remove("attachmentId");
    map.remove("bytes");
    text.replace(&format!(" {bytes} bytes"), " N bytes")
}

#[test]
fn the_tool_answers_as_the_reference_does() {
    let golden: serde_json::Value = load_golden("agent", "read_image.json");
    let tool = read_image_tool("unused".into());
    let schema = tool.schema();
    let mut report = Report::default();
    report.check(
        || "schema".into(),
        json!({ "name": schema.name, "description": schema.description,
            "parameters": Value::Object(schema.parameters.clone()) })
        .to_string(),
        golden["schema"].to_string(),
    );
    for case in golden["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        // The golden was recorded on Unix, with `/` in its paths.
        if cfg!(windows) && case["got"]["text"].as_str().unwrap().contains("${ws}") {
            continue;
        }
        let place = Place::new(case["vision"].as_bool().unwrap_or(true));
        for folder in case["folders"].as_array().into_iter().flatten() {
            fs::create_dir_all(place.path(folder.as_str().unwrap())).unwrap();
        }
        let mut hashes = Vec::new();
        for (file, content) in case["files"].as_object().into_iter().flatten() {
            let data = file_bytes(content);
            let path = place.path(file);
            fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
            hashes.push(format!(
                "sha256:{}",
                Sha256::digest(&data)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ));
            fs::write(path, data).unwrap();
        }
        let path = case["path"]
            .as_str()
            .unwrap()
            .replace("${ws}", &place.session.cwd);
        let marked = |text: &str| text.replace(&place.session.cwd, "${ws}");
        let want = &case["got"];
        let mut want_text = want["text"].as_str().unwrap().to_string();
        let mut want_attachment = want.get("attachment").cloned();
        let (mut got_text, mut got_attachment, is_error, info) = match place.read(&path) {
            Ok(output) => {
                let ContentBlock::Text { text, .. } = &output.content[0] else {
                    panic!("{name}: the text comes first");
                };
                (marked(text), attachment_of(&output), false, None)
            }
            Err(error) => (
                marked(&format!("Error: {}", error.message)),
                None,
                true,
                error
                    .info
                    .map(|(name, code)| serde_json::json!({ "name": name, "code": code })),
            ),
        };
        // A picture stored as it came keeps the hash of its file.
        if let (Some(got), Some(want)) = (&mut got_attachment, &mut want_attachment)
            && !hashes.iter().any(|hash| want["attachmentId"] == **hash)
        {
            got_text = without_encoder_facts(&got_text, got);
            want_text = without_encoder_facts(&want_text, want);
        }
        report.check(|| name.into(), got_text, want_text);
        report.check(
            || format!("{name}: attachment"),
            got_attachment,
            want_attachment,
        );
        report.check(
            || format!("{name}: failed"),
            is_error,
            want["isError"].as_bool().unwrap_or(false),
        );
        report.check(|| format!("{name}: kind"), info, want.get("info").cloned());
    }
    report.finish("read_image");
}

fn gradient_png(width: u32, height: u32) -> Vec<u8> {
    // A PNG with stored (uncompressed) blocks, so that no encoder is needed here.
    fn crc(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0u32, |mut crc, byte| {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
            crc
        })
    }
    let chunk = |kind: &[u8], body: &[u8]| {
        let named = [kind, body].concat();
        [
            &(body.len() as u32).to_be_bytes()[..],
            &named,
            &crc(&named).to_be_bytes(),
        ]
        .concat()
    };
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.extend([(x % 256) as u8, (y % 256) as u8, 90]);
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks = raw.chunks(0xffff);
    let count = blocks.len();
    for (index, block) in blocks.enumerate() {
        zlib.push(u8::from(index + 1 == count));
        let length = block.len() as u16;
        zlib.extend(length.to_le_bytes());
        zlib.extend((!length).to_le_bytes());
        zlib.extend(block);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), byte| {
        let a = (a + u32::from(*byte)) % 65521;
        (a, (b + a) % 65521)
    });
    zlib.extend(((b << 16) | a).to_be_bytes());
    let header = [
        &width.to_be_bytes()[..],
        &height.to_be_bytes(),
        &[8, 2, 0, 0, 0],
    ]
    .concat();
    [
        &b"\x89PNG\r\n\x1a\n"[..],
        &chunk(b"IHDR", &header),
        &chunk(b"IDAT", &zlib),
        &chunk(b"IEND", b""),
    ]
    .concat()
}

#[test]
fn a_model_request_takes_a_stored_picture_within_its_byte_limit() {
    let place = Place::new(true);
    let data = gradient_png(700, 500);
    assert!(data.len() > 1024 * 1024);
    fs::write(place.path("heavy.png"), &data).unwrap();
    let output = place.read("heavy.png").unwrap();
    let ContentBlock::Image { attachment } = &output.content[1] else {
        panic!("the picture comes second");
    };
    // Stored as it came, and too heavy for a request.
    assert_eq!(attachment["bytes"].as_u64(), Some(data.len() as u64));
    let images = StoredImages::new(&place.session.host, &place.home);
    let picture = images.load(attachment).unwrap();
    assert_eq!(picture.media_type, "image/jpeg");
    assert!(picture.data.len() <= 1024 * 1024);
    assert_eq!(images.load(attachment).unwrap(), picture);
    assert_eq!(
        images.load(&json!({ "attachmentId": "sha256:../up" })),
        Err("Attachment reference is invalid.".to_string())
    );
}

/// What Node's own `fs` says of these paths. The goldens are recorded with Bun, which words it
/// otherwise, and the harness runs under Node.
#[cfg(unix)]
#[test]
fn a_path_with_a_nul_byte_is_refused_in_the_words_of_node() {
    let long = format!("/nowhere/{}\0.png", "long/".repeat(40));
    let cut = format!("'/nowhere/{}lon...", "long/".repeat(23));
    let cases = [
        ("/nowhere/a\0b.png", r"'/nowhere/a\x00b.png'"),
        ("/nowhere/it's\0.png", r#""/nowhere/it's\x00.png""#),
        (
            "/nowhere/it's \"here\"\0.png",
            r#"`/nowhere/it's "here"\x00.png`"#,
        ),
        (long.as_str(), cut.as_str()),
    ];
    let place = Place::new(true);
    for (path, shown) in cases {
        assert_eq!(
            place.read(path).unwrap_err().message,
            format!(
                "The argument 'path' must be a string, Uint8Array, or URL without null bytes. Received {shown}"
            )
        );
    }
}

#[test]
fn a_cancelled_call_reads_nothing() {
    let place = Place::new(true);
    fs::write(place.path("a.png"), gradient_png(2, 2)).unwrap();
    let tool = read_image_tool(place.home.clone());
    let cancel = CancelToken::new();
    cancel.cancel();
    let arguments = json!({ "file_path": "a.png" });
    let error = tool
        .execute(
            arguments.as_object().unwrap(),
            &ToolCall {
                id: "c1",
                session: &place.session,
                cancel: &cancel,
            },
        )
        .unwrap_err();
    assert_eq!(error.message, "read aborted");
    assert!(
        !std::path::Path::new(&place.home)
            .join("attachments")
            .exists()
    );
}
