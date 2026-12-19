//! The frames of a slot's one request and of its outputs (ADR 0055, decision 3;
//! docs/verification.md, "Slots").
//!
//! The worker writes the request to the slot's standard input: [`MAGIC`], then a header frame
//! (the plan, as JSON), a key frame (the per-lease key), the inputs' bytes in data frames, in the
//! order the header lists them, and an end frame. Standard input then closes. Each input is
//! announced with its length and SHA-256, and the slot refuses a request whose bytes differ.
//!
//! The slot answers on its standard output: [`MAGIC`], then for each output a header frame (its
//! name, length and SHA-256) and its bytes in data frames, then one result frame. Every frame after
//! the magic is sealed with ChaCha20-Poly1305 under the per-lease key. The nonce is the frame's
//! number in the stream, and the associated data binds the frame's kind, the lease and its
//! generation, so a frame cannot be moved, repeated, left out or taken from another lease without
//! the worker seeing it. The worker hashes every output itself and bounds what it reads.
//!
//! Every frame is a kind byte, a payload length as a big-endian `u32`, and the payload. A frame
//! the reader does not expect, a payload over [`MAX_FRAME`] (plus the tag), a stream that ends
//! early, bytes after the end, and more than a role's caps are faults ([`Fault`]).

use std::io::{Read, Write};

use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The first bytes of a request and of an answer: the protocol and its version.
pub const MAGIC: &[u8; 8] = b"QEDSLOT1";
/// The schema of a request's header.
pub const SCHEMA: &str = "qed.slot-request/v1";
/// The bytes of a per-lease key.
pub const KEY_BYTES: usize = 32;
/// The bytes the AEAD adds to each sealed frame.
pub const TAG_BYTES: usize = 16;
/// The most one frame's payload may hold before it is sealed: a header, or one chunk of an input
/// or an output.
pub const MAX_FRAME: usize = 1 << 20;
/// The most a request's or an output's header may hold.
pub const MAX_HEADER: usize = 64 << 10;
/// The most outputs one answer may hold.
pub const MAX_OUTPUTS: usize = 64;
/// The most inputs one request may hold.
pub const MAX_INPUTS: usize = 64;

/// Frame kinds of a request.
pub const HEADER: u8 = 1;
pub const KEY: u8 = 2;
pub const INPUT: u8 = 3;
pub const END: u8 = 4;
/// Frame kinds of an answer.
pub const OUTPUT: u8 = 0x11;
pub const DATA: u8 = 0x12;
pub const RESULT: u8 = 0x1f;

/// What one role may receive and send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// The inputs of one request together, in bytes.
    pub input_bytes: u64,
    /// The outputs of one answer together, in bytes.
    pub output_bytes: u64,
    /// The role's log on standard error, in bytes; the rest is dropped with a note.
    pub log_bytes: u64,
}

/// A per-lease key. Its bytes never reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct LeaseKey(pub [u8; KEY_BYTES]);

impl std::fmt::Debug for LeaseKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LeaseKey(…)")
    }
}

impl Drop for LeaseKey {
    /// A key is gone from memory once its lease no longer needs it.
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: `byte` is a valid, aligned reference into this key.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

impl LeaseKey {
    /// A fresh key from the operating system's generator.
    pub fn generate() -> anyhow::Result<LeaseKey> {
        let mut key = [0u8; KEY_BYTES];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key)
            .map_err(|_| anyhow::anyhow!("the system's random generator failed"))?;
        Ok(LeaseKey(key))
    }
}

/// An input of a request, as its header announces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputMeta {
    /// `[a-z0-9_-]{1,64}`; the plan names it as `{input:<name>}`.
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    /// The slot replaces the plan's input placeholders in this input's text before the command
    /// reads it (a configuration that names another input's path).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub template: bool,
}

/// A request's header: the lease and the plan of the one command the slot runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub schema: String,
    /// The lease's id and generation (`slot_leases`), bound into every output frame.
    pub lease: uuid::Uuid,
    pub generation: i64,
    /// The role the slot was made for; a slot of another role refuses the request.
    pub role: String,
    /// For a kernel role, the kernel of the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// The digest of the import closure the pool's slots load before their lease (ADR 0056,
    /// decision 5); `None` for a self-contained export. A slot refuses a request whose closure is
    /// not the one it loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<String>,
    /// The command, with `{input:<name>}` where an input's path goes.
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Wall seconds the command may take; the slot then ends it.
    pub timeout_secs: u64,
    /// CPU seconds the command may use (`RLIMIT_CPU`).
    pub cpu_secs: u64,
    pub inputs: Vec<InputMeta>,
}

/// A request as the slot read and checked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub header: Header,
    pub key: LeaseKey,
    /// The inputs' bytes, in the header's order.
    pub inputs: Vec<Vec<u8>>,
}

/// An output as its header frame announces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputMeta {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

/// How the slot's command ended, as the slot saw it. The worker takes the exit code from the API
/// server and requires that it agrees with this ([`SlotResult::exit_status`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    /// The command reached the slot's CPU or wall limit, which are shorter than the step's: its
    /// end says nothing about its input, and the worker runs the step again elsewhere.
    #[serde(default)]
    pub budget: bool,
    /// The slot could not serve the request; the command's outcome says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<String>,
    /// The outputs written before this frame.
    pub outputs: u32,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    /// The command's log was cut at the role's cap.
    #[serde(default)]
    pub log_truncated: bool,
}

/// The exit code `qed-verify slot` ends with when it could not serve a request.
pub const FAULT_EXIT: i32 = 121;

impl SlotResult {
    /// The exit code of the slot's process, which the container's status reports: the command's
    /// own, 128 and the signal for a command a signal ended, [`FAULT_EXIT`] for a fault.
    pub fn exit_status(&self) -> i32 {
        if self.fault.is_some() {
            return FAULT_EXIT;
        }
        match (self.exit_code, self.signal) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => FAULT_EXIT,
        }
    }
}

/// Why a stream of frames is refused. Each is a fault of the slot, never a verdict.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    #[error("the stream does not start with the slot protocol's magic")]
    Magic,
    #[error("the stream ended before {0}")]
    Truncated(&'static str),
    #[error("a frame of kind {got} came where {expected} was expected")]
    Order { got: u8, expected: &'static str },
    #[error("a frame announces {bytes} bytes, more than {most}")]
    Frame { bytes: u64, most: u64 },
    #[error("{what} would hold {bytes} bytes, more than the role's {most}")]
    Oversized {
        what: &'static str,
        bytes: u64,
        most: u64,
    },
    #[error("the header is not a request this slot reads: {0}")]
    Header(String),
    #[error("the key frame holds {0} bytes, not 32")]
    Key(usize),
    #[error("input {0} does not have the SHA-256 its header names")]
    InputHash(String),
    #[error("output {0} does not have the SHA-256 its header names")]
    OutputHash(String),
    #[error("{0} bytes came after the end frame")]
    Trailing(u64),
    #[error("a sealed frame does not open under the lease's key")]
    Seal,
    #[error("the stream could not be read: {0}")]
    Io(String),
}

impl Fault {
    /// A label for metrics, from a fixed set.
    pub fn label(&self) -> &'static str {
        match self {
            Fault::Magic | Fault::Order { .. } | Fault::Header(_) | Fault::Key(_) => "frame",
            Fault::Truncated(_) => "truncated",
            Fault::Frame { .. } | Fault::Oversized { .. } => "size",
            Fault::InputHash(_) | Fault::OutputHash(_) => "hash",
            Fault::Trailing(_) => "trailing",
            Fault::Seal => "seal",
            Fault::Io(_) => "io",
        }
    }
}

/// Whether `name` may name an input: `[a-z0-9_-]{1,64}`.
pub fn input_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Whether `name` may name an output: a relative path of plain parts, at most 255 bytes.
pub fn output_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('/')
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\0'))
}

fn hex_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn frame_head(kind: u8, len: usize) -> [u8; 5] {
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(len as u32).to_be_bytes());
    head
}

/// The frames of a request, each as the bytes to write: the magic and the header first, the end
/// last. The worker writes them in order and then closes the slot's standard input.
pub fn request_frames(
    header: &Header,
    key: &LeaseKey,
    inputs: &[&[u8]],
) -> anyhow::Result<Vec<Vec<u8>>> {
    anyhow::ensure!(
        header.inputs.len() == inputs.len(),
        "the header names {} inputs and {} were given",
        header.inputs.len(),
        inputs.len()
    );
    let mut frames = vec![request_head(header, key)?];
    for input in inputs {
        for chunk in input.chunks(MAX_FRAME) {
            let mut frame = input_head(chunk.len()).to_vec();
            frame.extend_from_slice(chunk);
            frames.push(frame);
        }
    }
    frames.push(request_end().to_vec());
    Ok(frames)
}

/// The start of a request: the magic, the header and the key. The inputs follow in frames of at
/// most [`MAX_FRAME`] bytes, each after its [`input_head`], in the header's order, then
/// [`request_end`]. A writer that streams its inputs holds one frame at a time.
pub fn request_head(header: &Header, key: &LeaseKey) -> anyhow::Result<Vec<u8>> {
    let json = serde_json::to_vec(header)?;
    anyhow::ensure!(
        json.len() <= MAX_HEADER,
        "a request header of {} bytes",
        json.len()
    );
    let mut head = MAGIC.to_vec();
    head.extend_from_slice(&frame_head(HEADER, json.len()));
    head.extend_from_slice(&json);
    head.extend_from_slice(&frame_head(KEY, KEY_BYTES));
    head.extend_from_slice(&key.0);
    Ok(head)
}

/// The head of an input frame of `len` bytes, at most [`MAX_FRAME`].
pub fn input_head(len: usize) -> [u8; 5] {
    debug_assert!(len <= MAX_FRAME);
    frame_head(INPUT, len)
}

/// The end frame of a request.
pub fn request_end() -> [u8; 5] {
    frame_head(END, 0)
}

/// Read exactly `buf.len()` bytes, or say what was being read when the stream ended.
fn read_full(r: &mut impl Read, buf: &mut [u8], what: &'static str) -> Result<(), Fault> {
    let mut at = 0;
    while at < buf.len() {
        match r.read(&mut buf[at..]) {
            Ok(0) => return Err(Fault::Truncated(what)),
            Ok(n) => at += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Fault::Io(e.to_string())),
        }
    }
    Ok(())
}

/// A frame's kind and length, with the length bounded by `most`.
fn read_head(r: &mut impl Read, most: usize, what: &'static str) -> Result<(u8, usize), Fault> {
    let mut head = [0u8; 5];
    read_full(r, &mut head, what)?;
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > most {
        return Err(Fault::Frame {
            bytes: len as u64,
            most: most as u64,
        });
    }
    Ok((head[0], len))
}

/// Where a request's inputs go as they arrive, one after another in the header's order.
pub trait InputSink {
    /// Input `index` of the header starts.
    fn begin(&mut self, index: usize, meta: &InputMeta) -> std::io::Result<()>;
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    /// All of the input's bytes came, of the SHA-256 its header names.
    fn end(&mut self) -> std::io::Result<()>;
}

/// Keeps a request's inputs in memory.
#[derive(Default)]
pub struct Collect(pub Vec<Vec<u8>>);

impl InputSink for Collect {
    fn begin(&mut self, _: usize, meta: &InputMeta) -> std::io::Result<()> {
        self.0
            .push(Vec::with_capacity(meta.bytes.min(MAX_FRAME as u64) as usize));
        Ok(())
    }
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(last) = self.0.last_mut() {
            last.extend_from_slice(bytes);
        }
        Ok(())
    }
    fn end(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Read and check one request from `r`, with its inputs in memory, and require that the stream
/// ends after it.
pub fn read_request(r: &mut impl Read, caps: &Caps) -> Result<Request, Fault> {
    let mut inputs = Collect::default();
    let (header, key) = read_request_into(r, caps, &mut inputs)?;
    let mut rest = [0u8; 4096];
    loop {
        match r.read(&mut rest) {
            Ok(0) => break,
            Ok(n) => return Err(Fault::Trailing(n as u64)),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Fault::Io(e.to_string())),
        }
    }
    Ok(Request {
        header,
        key,
        inputs: inputs.0,
    })
}

/// Read and check one request from `r`: the frames in their order, each within its bounds, the
/// inputs within `caps` and of the SHA-256 the header names, up to the end frame. The inputs'
/// bytes go to `sink` as they arrive; a request that fails leaves the sink to be dropped. Whether
/// anything follows the end frame is the caller's to check: a slot does so before it runs the
/// command and again before it answers, without waiting for its standard input to close, which an
/// attach without the stream-close message of `v5.channel.k8s.io` cannot do alone.
pub fn read_request_into(
    r: &mut impl Read,
    caps: &Caps,
    sink: &mut dyn InputSink,
) -> Result<(Header, LeaseKey), Fault> {
    let io = |e: std::io::Error| Fault::Io(e.to_string());
    let mut magic = [0u8; 8];
    read_full(r, &mut magic, "the magic")?;
    if &magic != MAGIC {
        return Err(Fault::Magic);
    }
    let (kind, len) = read_head(r, MAX_HEADER, "the header")?;
    if kind != HEADER {
        return Err(Fault::Order {
            got: kind,
            expected: "the header",
        });
    }
    let mut json = vec![0u8; len];
    read_full(r, &mut json, "the header")?;
    let header: Header = serde_json::from_slice(&json).map_err(|e| Fault::Header(e.to_string()))?;
    check_header(&header, caps)?;
    let (kind, len) = read_head(r, KEY_BYTES, "the key")?;
    if kind != KEY {
        return Err(Fault::Order {
            got: kind,
            expected: "the key",
        });
    }
    if len != KEY_BYTES {
        return Err(Fault::Key(len));
    }
    let mut key = [0u8; KEY_BYTES];
    read_full(r, &mut key, "the key")?;
    // The input being read: its index, the bytes it has had, and their hash so far.
    let mut index = 0;
    let mut have = 0u64;
    let mut hash = Sha256::new();
    // Close every input whose bytes are all in (inputs of no bytes have no frame) and open the
    // next one.
    let settle = |index: &mut usize,
                  have: &mut u64,
                  hash: &mut Sha256,
                  sink: &mut dyn InputSink,
                  opening: bool|
     -> Result<(), Fault> {
        if opening && let Some(meta) = header.inputs.get(*index) {
            sink.begin(*index, meta).map_err(io)?;
        }
        while let Some(meta) = header.inputs.get(*index)
            && *have == meta.bytes
        {
            if hex::encode(std::mem::take(hash).finalize()) != meta.sha256 {
                return Err(Fault::InputHash(meta.name.clone()));
            }
            sink.end().map_err(io)?;
            *index += 1;
            *have = 0;
            if let Some(next) = header.inputs.get(*index) {
                sink.begin(*index, next).map_err(io)?;
            }
        }
        Ok(())
    };
    settle(&mut index, &mut have, &mut hash, sink, true)?;
    let mut chunk = vec![0u8; MAX_FRAME];
    loop {
        let (kind, len) = read_head(r, MAX_FRAME, "the end frame")?;
        match kind {
            INPUT => {
                let Some(meta) = header.inputs.get(index) else {
                    return Err(Fault::Order {
                        got: kind,
                        expected: "the end frame",
                    });
                };
                if len == 0 || have + len as u64 > meta.bytes {
                    return Err(Fault::Oversized {
                        what: "an input",
                        bytes: have + len as u64,
                        most: meta.bytes,
                    });
                }
                read_full(r, &mut chunk[..len], "an input's end")?;
                hash.update(&chunk[..len]);
                sink.write(&chunk[..len]).map_err(io)?;
                have += len as u64;
                settle(&mut index, &mut have, &mut hash, sink, false)?;
            }
            END => {
                if len != 0 {
                    return Err(Fault::Frame {
                        bytes: len as u64,
                        most: 0,
                    });
                }
                if index != header.inputs.len() {
                    return Err(Fault::Truncated("every input"));
                }
                break;
            }
            got => {
                return Err(Fault::Order {
                    got,
                    expected: "an input or the end frame",
                });
            }
        }
    }
    Ok((header, LeaseKey(key)))
}

/// A header's own rules, before any input is read: its schema, its inputs' names and sizes.
fn check_header(header: &Header, caps: &Caps) -> Result<(), Fault> {
    if header.schema != SCHEMA {
        return Err(Fault::Header(format!("schema {:?}", header.schema)));
    }
    if header.inputs.len() > MAX_INPUTS {
        return Err(Fault::Header(format!("{} inputs", header.inputs.len())));
    }
    if header.argv.is_empty() {
        return Err(Fault::Header("an empty command".into()));
    }
    let mut total = 0u64;
    let mut names = std::collections::BTreeSet::new();
    for input in &header.inputs {
        if !input_name_ok(&input.name) || !names.insert(input.name.as_str()) {
            return Err(Fault::Header(format!("input name {:?}", input.name)));
        }
        if input.sha256.len() != 64 || !input.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Fault::Header(format!(
                "input {} has no SHA-256",
                input.name
            )));
        }
        total = total.saturating_add(input.bytes);
    }
    if total > caps.input_bytes {
        return Err(Fault::Oversized {
            what: "the inputs",
            bytes: total,
            most: caps.input_bytes,
        });
    }
    Ok(())
}

/// The sealing of one answer's frames under its lease.
struct Seal {
    key: LessSafeKey,
    lease: uuid::Uuid,
    generation: i64,
    seq: u64,
}

impl Seal {
    fn new(key: &LeaseKey, lease: uuid::Uuid, generation: i64) -> Seal {
        // A 32-byte key is what ChaCha20-Poly1305 takes, so this cannot fail.
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &key.0)
            .unwrap_or_else(|_| unreachable!("ChaCha20-Poly1305 takes a 32-byte key"));
        Seal {
            key: LessSafeKey::new(unbound),
            lease,
            generation,
            seq: 0,
        }
    }

    fn nonce(&self) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.seq.to_be_bytes());
        Nonce::assume_unique_for_key(n)
    }

    fn aad(&self, kind: u8) -> [u8; 33] {
        let mut aad = [0u8; 33];
        aad[..8].copy_from_slice(MAGIC);
        aad[8] = kind;
        aad[9..25].copy_from_slice(self.lease.as_bytes());
        aad[25..].copy_from_slice(&self.generation.to_be_bytes());
        aad
    }

    fn seal(&mut self, kind: u8, plain: &[u8]) -> Vec<u8> {
        let mut body = plain.to_vec();
        let nonce = self.nonce();
        let aad = self.aad(kind);
        // Fails only past the AEAD's message length, which MAX_FRAME is far below.
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(aad), &mut body)
            .unwrap_or_else(|_| unreachable!("a frame is far below the AEAD's limit"));
        self.seq += 1;
        let mut frame = frame_head(kind, body.len()).to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    fn open(&mut self, kind: u8, sealed: &[u8]) -> Result<Vec<u8>, Fault> {
        let mut body = sealed.to_vec();
        let nonce = self.nonce();
        let aad = self.aad(kind);
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(aad), &mut body)
            .map_err(|_| Fault::Seal)?
            .to_vec();
        self.seq += 1;
        Ok(plain)
    }
}

/// Writes one answer: the magic, the outputs and the result, each frame sealed.
pub struct AnswerWriter<W: Write> {
    w: W,
    seal: Seal,
    caps: Caps,
    written: u64,
    outputs: u32,
}

impl<W: Write> AnswerWriter<W> {
    pub fn start(
        mut w: W,
        key: &LeaseKey,
        lease: uuid::Uuid,
        generation: i64,
        caps: Caps,
    ) -> std::io::Result<Self> {
        w.write_all(MAGIC)?;
        Ok(AnswerWriter {
            w,
            seal: Seal::new(key, lease, generation),
            caps,
            written: 0,
            outputs: 0,
        })
    }

    /// Write one output. Refused, writing nothing, past the role's caps or with a bad name.
    pub fn output(&mut self, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(output_name_ok(name), "output name {name:?}");
        anyhow::ensure!(
            (self.outputs as usize) < MAX_OUTPUTS,
            "more than {MAX_OUTPUTS} outputs"
        );
        let total = self.written.saturating_add(bytes.len() as u64);
        anyhow::ensure!(
            total <= self.caps.output_bytes,
            "the outputs would hold {total} bytes, more than the role's {}",
            self.caps.output_bytes
        );
        let meta = serde_json::to_vec(&OutputMeta {
            name: name.into(),
            bytes: bytes.len() as u64,
            sha256: hex_sha256(bytes),
        })?;
        let frame = self.seal.seal(OUTPUT, &meta);
        self.w.write_all(&frame)?;
        for chunk in bytes.chunks(MAX_FRAME) {
            let frame = self.seal.seal(DATA, chunk);
            self.w.write_all(&frame)?;
        }
        self.written = total;
        self.outputs += 1;
        Ok(())
    }

    /// Write the result, the last frame, and flush.
    pub fn result(mut self, result: &SlotResult) -> std::io::Result<()> {
        let mut result = result.clone();
        result.outputs = self.outputs;
        let json = serde_json::to_vec(&result).map_err(std::io::Error::other)?;
        let frame = self.seal.seal(RESULT, &json);
        self.w.write_all(&frame)?;
        self.w.flush()
    }
}

/// An answer as the worker read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Each output's name and bytes, as the worker hashed them, in the order written.
    pub outputs: Vec<(String, Vec<u8>)>,
    pub result: SlotResult,
}

/// Reads an answer as its bytes arrive, without blocking: push what came, then finish at the
/// stream's end. Every frame must open under the lease's key, in order; the outputs stay within
/// the caps, each of the SHA-256 its header names; nothing may follow the result.
pub struct AnswerReader {
    seal: Seal,
    caps: Caps,
    buf: Vec<u8>,
    magic: bool,
    current: Option<(OutputMeta, Vec<u8>)>,
    outputs: Vec<(String, Vec<u8>)>,
    total: u64,
    result: Option<SlotResult>,
    /// Every byte read, the magic included, for the attach channel's bound.
    pub read: u64,
}

impl AnswerReader {
    pub fn new(key: &LeaseKey, lease: uuid::Uuid, generation: i64, caps: Caps) -> AnswerReader {
        AnswerReader {
            seal: Seal::new(key, lease, generation),
            caps,
            buf: Vec::new(),
            magic: false,
            current: None,
            outputs: Vec::new(),
            total: 0,
            result: None,
            read: 0,
        }
    }

    /// The most bytes a whole answer within the caps may take on the wire.
    pub fn most_bytes(caps: &Caps) -> u64 {
        let frames = caps.output_bytes / MAX_FRAME as u64 + 2 * MAX_OUTPUTS as u64 + 2;
        MAGIC.len() as u64 + caps.output_bytes + frames * (5 + TAG_BYTES as u64) + {
            // Output headers and the result.
            (MAX_OUTPUTS as u64 + 1) * MAX_HEADER as u64
        }
    }

    /// Whether the result frame came.
    pub fn done(&self) -> bool {
        self.result.is_some()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        self.read += bytes.len() as u64;
        if self.result.is_some() && !bytes.is_empty() {
            return Err(Fault::Trailing(bytes.len() as u64));
        }
        self.buf.extend_from_slice(bytes);
        if !self.magic {
            if self.buf.len() < MAGIC.len() {
                return if MAGIC.starts_with(&self.buf) {
                    Ok(())
                } else {
                    Err(Fault::Magic)
                };
            }
            if &self.buf[..MAGIC.len()] != MAGIC {
                return Err(Fault::Magic);
            }
            self.buf.drain(..MAGIC.len());
            self.magic = true;
        }
        loop {
            if self.buf.len() < 5 {
                return Ok(());
            }
            let kind = self.buf[0];
            let len =
                u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
            let most = match kind {
                OUTPUT | RESULT => MAX_HEADER + TAG_BYTES,
                _ => MAX_FRAME + TAG_BYTES,
            };
            if len > most || len < TAG_BYTES {
                return Err(Fault::Frame {
                    bytes: len as u64,
                    most: most as u64,
                });
            }
            if self.buf.len() < 5 + len {
                return Ok(());
            }
            let sealed: Vec<u8> = self.buf.drain(..5 + len).skip(5).collect();
            self.frame(kind, &sealed)?;
            if self.result.is_some() {
                return match self.buf.len() {
                    0 => Ok(()),
                    n => Err(Fault::Trailing(n as u64)),
                };
            }
        }
    }

    fn frame(&mut self, kind: u8, sealed: &[u8]) -> Result<(), Fault> {
        let plain = self.seal.open(kind, sealed)?;
        match kind {
            OUTPUT => {
                if self.current.is_some() {
                    return Err(Fault::Truncated("an output's end"));
                }
                if self.outputs.len() >= MAX_OUTPUTS {
                    return Err(Fault::Oversized {
                        what: "the outputs' count",
                        bytes: self.outputs.len() as u64 + 1,
                        most: MAX_OUTPUTS as u64,
                    });
                }
                let meta: OutputMeta =
                    serde_json::from_slice(&plain).map_err(|e| Fault::Header(e.to_string()))?;
                if !output_name_ok(&meta.name)
                    || self.outputs.iter().any(|(name, _)| *name == meta.name)
                {
                    return Err(Fault::Header(format!("output name {:?}", meta.name)));
                }
                let total = self.total.saturating_add(meta.bytes);
                if total > self.caps.output_bytes {
                    return Err(Fault::Oversized {
                        what: "the outputs",
                        bytes: total,
                        most: self.caps.output_bytes,
                    });
                }
                self.total = total;
                self.current = Some((meta, Vec::new()));
                self.close_output()
            }
            DATA => {
                let Some((meta, bytes)) = self.current.as_mut() else {
                    return Err(Fault::Order {
                        got: kind,
                        expected: "an output's header or the result",
                    });
                };
                if plain.is_empty() || bytes.len() as u64 + plain.len() as u64 > meta.bytes {
                    return Err(Fault::Oversized {
                        what: "an output",
                        bytes: bytes.len() as u64 + plain.len() as u64,
                        most: meta.bytes,
                    });
                }
                bytes.extend_from_slice(&plain);
                self.close_output()
            }
            RESULT => {
                if self.current.is_some() {
                    return Err(Fault::Truncated("an output's end"));
                }
                let result: SlotResult =
                    serde_json::from_slice(&plain).map_err(|e| Fault::Header(e.to_string()))?;
                if result.outputs as usize != self.outputs.len() {
                    return Err(Fault::Header(format!(
                        "the result counts {} outputs and {} came",
                        result.outputs,
                        self.outputs.len()
                    )));
                }
                self.result = Some(result);
                Ok(())
            }
            got => Err(Fault::Order {
                got,
                expected: "an output or the result",
            }),
        }
    }

    /// An output whose bytes are all in is checked against its header and kept.
    fn close_output(&mut self) -> Result<(), Fault> {
        let complete =
            matches!(&self.current, Some((meta, bytes)) if bytes.len() as u64 == meta.bytes);
        if complete && let Some((meta, bytes)) = self.current.take() {
            if hex_sha256(&bytes) != meta.sha256 {
                return Err(Fault::OutputHash(meta.name));
            }
            self.outputs.push((meta.name, bytes));
        }
        Ok(())
    }

    /// The answer, once the stream ended. A stream that ended before the result is a fault.
    pub fn finish(self) -> Result<Answer, Fault> {
        if !self.magic {
            return Err(Fault::Truncated("the magic"));
        }
        match self.result {
            Some(result) => Ok(Answer {
                outputs: self.outputs,
                result,
            }),
            None if !self.buf.is_empty() => Err(Fault::Truncated("a frame's end")),
            None => Err(Fault::Truncated("the result")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: Caps = Caps {
        input_bytes: 4 << 20,
        output_bytes: 4 << 20,
        log_bytes: 1 << 20,
    };

    fn header(inputs: &[(&str, &[u8])]) -> Header {
        Header {
            schema: SCHEMA.into(),
            lease: uuid::Uuid::from_u128(7),
            generation: 42,
            role: "test".into(),
            kernel: None,
            closure: None,
            argv: vec!["qed-slot-test".into(), "echo".into()],
            env: vec![],
            timeout_secs: 10,
            cpu_secs: 10,
            inputs: inputs
                .iter()
                .map(|(name, bytes)| InputMeta {
                    name: (*name).into(),
                    bytes: bytes.len() as u64,
                    sha256: hex_sha256(bytes),
                    template: false,
                })
                .collect(),
        }
    }

    fn key() -> LeaseKey {
        LeaseKey([9u8; KEY_BYTES])
    }

    fn bytes_of(frames: Vec<Vec<u8>>) -> Vec<u8> {
        frames.concat()
    }

    #[test]
    fn a_request_reads_back_with_its_inputs() {
        let big = vec![7u8; MAX_FRAME * 2 + 3];
        let inputs: [(&str, &[u8]); 3] = [("export", &big), ("empty", b""), ("config", b"{}")];
        let h = header(&inputs);
        let frames = request_frames(&h, &key(), &inputs.map(|(_, b)| b)).unwrap();
        let read = read_request(&mut &bytes_of(frames)[..], &CAPS).unwrap();
        assert_eq!(read.header, h);
        assert_eq!(read.key, key());
        assert_eq!(read.inputs, vec![big, vec![], b"{}".to_vec()]);
    }

    #[test]
    fn a_malformed_request_is_a_fault() {
        let inputs: [(&str, &[u8]); 1] = [("export", b"abc")];
        let good = bytes_of(request_frames(&header(&inputs), &key(), &[b"abc"]).unwrap());
        let fault = |bytes: &[u8]| read_request(&mut &bytes[..], &CAPS).unwrap_err();
        // Another magic.
        let mut other = good.clone();
        other[0] = b'X';
        assert_eq!(fault(&other), Fault::Magic);
        // Cut anywhere before the end frame.
        for cut in [0, 5, 8, 12, good.len() - 6, good.len() - 1] {
            assert!(
                matches!(fault(&good[..cut]), Fault::Truncated(_)),
                "cut at {cut}: {:?}",
                fault(&good[..cut])
            );
        }
        // Data after the end frame: the qualification's "stdin data after the request".
        let mut trailing = good.clone();
        trailing.extend_from_slice(b"more");
        assert_eq!(fault(&trailing), Fault::Trailing(4));
        // A frame longer than announced: the input frame claims more than the input has.
        let h = header(&inputs);
        let mut longer = bytes_of(request_frames(&h, &key(), &[b"abc"]).unwrap());
        let at = longer.len() - 5 - 3 - 5;
        longer[at + 4] = 4;
        longer.insert(at + 5 + 3, b'd');
        assert!(
            matches!(fault(&longer), Fault::Oversized { .. }),
            "{:?}",
            fault(&longer)
        );
        // A key of the wrong length.
        let json = serde_json::to_vec(&h).unwrap();
        let mut short_key = MAGIC.to_vec();
        short_key.extend_from_slice(&frame_head(HEADER, json.len()));
        short_key.extend_from_slice(&json);
        short_key.extend_from_slice(&frame_head(KEY, 16));
        short_key.extend_from_slice(&[0u8; 16]);
        assert_eq!(fault(&short_key), Fault::Key(16));
        // Frames out of order: the end before the key.
        let mut no_key = MAGIC.to_vec();
        no_key.extend_from_slice(&frame_head(HEADER, json.len()));
        no_key.extend_from_slice(&json);
        no_key.extend_from_slice(&frame_head(END, 0));
        assert!(matches!(fault(&no_key), Fault::Order { got: END, .. }));
        // A header that is no request.
        let mut not_json = MAGIC.to_vec();
        not_json.extend_from_slice(&frame_head(HEADER, 2));
        not_json.extend_from_slice(b"{]");
        assert!(matches!(fault(&not_json), Fault::Header(_)));
        // Another schema.
        let mut other_schema = h.clone();
        other_schema.schema = "qed.slot-request/v0".into();
        let frames = bytes_of(request_frames(&other_schema, &key(), &[b"abc"]).unwrap());
        assert!(matches!(fault(&frames), Fault::Header(_)));
        // An unknown field.
        let mut json: serde_json::Value = serde_json::to_value(&h).unwrap();
        json["extra"] = true.into();
        let json = serde_json::to_vec(&json).unwrap();
        let mut unknown = MAGIC.to_vec();
        unknown.extend_from_slice(&frame_head(HEADER, json.len()));
        unknown.extend_from_slice(&json);
        assert!(matches!(fault(&unknown), Fault::Header(_)));
    }

    #[test]
    fn an_input_of_other_bytes_is_refused() {
        let inputs: [(&str, &[u8]); 1] = [("export", b"abc")];
        let h = header(&inputs);
        let frames = bytes_of(request_frames(&h, &key(), &[b"abd"]).unwrap());
        assert_eq!(
            read_request(&mut &frames[..], &CAPS).unwrap_err(),
            Fault::InputHash("export".into())
        );
    }

    #[test]
    fn an_oversized_request_is_refused_before_its_inputs() {
        let caps = Caps {
            input_bytes: 2,
            ..CAPS
        };
        let inputs: [(&str, &[u8]); 1] = [("export", b"abc")];
        let frames = bytes_of(request_frames(&header(&inputs), &key(), &[b"abc"]).unwrap());
        assert!(matches!(
            read_request(&mut &frames[..], &caps).unwrap_err(),
            Fault::Oversized {
                what: "the inputs",
                ..
            }
        ));
        // A frame head that announces more than a frame may hold.
        let mut huge = MAGIC.to_vec();
        huge.extend_from_slice(&frame_head(HEADER, MAX_HEADER + 1));
        assert!(matches!(
            read_request(&mut &huge[..], &CAPS).unwrap_err(),
            Fault::Frame { .. }
        ));
    }

    #[test]
    fn bad_input_names_are_refused() {
        for name in ["", "Export", "../x", "a b", &"x".repeat(65)] {
            let inputs: [(&str, &[u8]); 1] = [(name, b"a")];
            let frames = bytes_of(request_frames(&header(&inputs), &key(), &[b"a"]).unwrap());
            assert!(
                matches!(
                    read_request(&mut &frames[..], &CAPS).unwrap_err(),
                    Fault::Header(_)
                ),
                "{name:?}"
            );
        }
        let inputs: [(&str, &[u8]); 2] = [("a", b"1"), ("a", b"2")];
        let frames = bytes_of(request_frames(&header(&inputs), &key(), &[b"1", b"2"]).unwrap());
        assert!(matches!(
            read_request(&mut &frames[..], &CAPS).unwrap_err(),
            Fault::Header(_)
        ));
    }

    fn read_answer(bytes: &[u8], chunk: usize) -> Result<Answer, Fault> {
        let mut r = AnswerReader::new(&key(), uuid::Uuid::from_u128(7), 42, CAPS);
        for c in bytes.chunks(chunk.max(1)) {
            r.push(c)?;
        }
        r.finish()
    }

    /// The bytes an answer writer produces for `outputs` and `result`.
    fn answer_bytes(outputs: &[(&str, &[u8])], result: &SlotResult) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut w =
            AnswerWriter::start(&mut buf, &key(), uuid::Uuid::from_u128(7), 42, CAPS).unwrap();
        for (name, bytes) in outputs {
            w.output(name, bytes).unwrap();
        }
        w.result(result).unwrap();
        buf
    }

    #[test]
    fn an_answer_reads_back_in_any_chunking() {
        let big = vec![3u8; MAX_FRAME + 10];
        let result = SlotResult {
            exit_code: Some(0),
            outputs: 2,
            ..Default::default()
        };
        let bytes = answer_bytes(&[("a/b", b"hello"), ("big", &big)], &result);
        for chunk in [1, 7, 4096, bytes.len()] {
            let a = read_answer(&bytes, chunk).unwrap();
            assert_eq!(
                a.outputs,
                vec![
                    ("a/b".to_string(), b"hello".to_vec()),
                    ("big".into(), big.clone())
                ]
            );
            assert_eq!(a.result, result);
        }
    }

    #[test]
    fn a_damaged_answer_is_a_fault() {
        let result = SlotResult {
            exit_code: Some(1),
            ..Default::default()
        };
        let good = answer_bytes(&[("out", b"payload")], &result);
        // A closed stream before the result frame.
        for cut in [3, 8, 20, good.len() - 1] {
            assert!(
                matches!(read_answer(&good[..cut], 5), Err(Fault::Truncated(_))),
                "cut at {cut}"
            );
        }
        // Output after the result frame.
        let mut after = good.clone();
        after.extend_from_slice(b"x");
        assert!(matches!(read_answer(&after, 3), Err(Fault::Trailing(_))));
        // A flipped bit anywhere in a sealed frame.
        for at in [MAGIC.len() + 6, good.len() - 3] {
            let mut flipped = good.clone();
            flipped[at] ^= 1;
            assert_eq!(read_answer(&flipped, 64), Err(Fault::Seal), "at {at}");
        }
        // Another lease's key, lease or generation.
        let other_key = LeaseKey([1u8; KEY_BYTES]);
        for (key, lease, generation) in [
            (other_key, uuid::Uuid::from_u128(7), 42),
            (key(), uuid::Uuid::from_u128(8), 42),
            (key(), uuid::Uuid::from_u128(7), 43),
        ] {
            let mut r = AnswerReader::new(&key, lease, generation, CAPS);
            assert_eq!(r.push(&good), Err(Fault::Seal));
        }
        // Frames out of order: the result's frame first is refused, as its sequence differs.
        let a = answer_bytes(&[], &result);
        let b = answer_bytes(&[("out", b"payload")], &result);
        let mut swapped = MAGIC.to_vec();
        swapped.extend_from_slice(&b[a.len()..]);
        assert!(read_answer(&swapped, 64).is_err());
        // A stream that is not the protocol.
        assert_eq!(read_answer(b"HTTP/1.1 500", 64), Err(Fault::Magic));
    }

    #[test]
    fn an_answer_over_its_caps_is_refused() {
        let caps = Caps {
            output_bytes: 4,
            ..CAPS
        };
        let result = SlotResult::default();
        // The writer refuses it.
        let mut buf = Vec::new();
        let mut w =
            AnswerWriter::start(&mut buf, &key(), uuid::Uuid::from_u128(7), 42, caps).unwrap();
        assert!(w.output("out", b"12345").is_err());
        // A writer with larger caps writes it, and the reader refuses it.
        let bytes = answer_bytes(&[("out", b"12345")], &result);
        let mut r = AnswerReader::new(&key(), uuid::Uuid::from_u128(7), 42, caps);
        assert!(matches!(r.push(&bytes), Err(Fault::Oversized { .. })));
        // An output with bad name.
        let mut buf = Vec::new();
        let mut w =
            AnswerWriter::start(&mut buf, &key(), uuid::Uuid::from_u128(7), 42, CAPS).unwrap();
        for bad in ["/abs", "../up", "a//b", ""] {
            assert!(w.output(bad, b"x").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_exit_status_follows_the_result() {
        let r = |exit_code, signal, fault: Option<&str>| SlotResult {
            exit_code,
            signal,
            fault: fault.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(r(Some(0), None, None).exit_status(), 0);
        assert_eq!(r(Some(1), None, None).exit_status(), 1);
        assert_eq!(r(None, Some(9), None).exit_status(), 137);
        assert_eq!(r(Some(0), None, Some("x")).exit_status(), FAULT_EXIT);
        assert_eq!(r(None, None, None).exit_status(), FAULT_EXIT);
    }
}
