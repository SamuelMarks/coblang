//! Pure-Rust ANSI Message Control System (MCS) local queue router.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// 4-level hierarchical queue identifier `(QUEUE, SUB-QUEUE-1, SUB-QUEUE-2, SUB-QUEUE-3)`.
pub type QueuePath = [String; 4];

/// Runtime `CD` direction code (`0` = `Input`, `1` = `Output`, `2` = `Io`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommCdDirKind {
    /// `CD ... FOR INPUT` (`87` bytes).
    Input,
    /// `CD ... FOR OUTPUT` (`10 + 13 * dest_occurs` bytes).
    Output,
    /// `CD ... FOR I-O` (`33` bytes).
    Io,
}

impl CommCdDirKind {
    /// Decodes a C-ABI integer code into [`CommCdDirKind`].
    ///
    /// # Arguments
    ///
    /// * `code` - Raw direction code (`1` = `Output`, `2` = `Io`, other = `Input`).
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::Output,
            2 => Self::Io,
            _ => Self::Input,
        }
    }

    /// Encodes this direction into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Input => 0,
            Self::Output => 1,
            Self::Io => 2,
        }
    }
}

/// Runtime `ENABLE` vs `DISABLE` action selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommToggleKind {
    /// `ENABLE`.
    Enable,
    /// `DISABLE`.
    Disable,
}

impl CommToggleKind {
    /// Decodes a C-ABI integer code (`0` = `Enable`, non-zero = `Disable`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw toggle action code.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        if code == 0 {
            Self::Enable
        } else {
            Self::Disable
        }
    }

    /// Encodes this toggle action into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Enable => 0,
            Self::Disable => 1,
        }
    }
}

/// Runtime endpoint mode on `ENABLE` / `DISABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommEndpointKind {
    /// `INPUT cd-name`.
    InputQueue,
    /// `INPUT TERMINAL cd-name`.
    InputTerminal,
    /// `I-O TERMINAL cd-name`.
    IoTerminal,
    /// `OUTPUT cd-name`.
    OutputDestination,
}

impl CommEndpointKind {
    /// Decodes a C-ABI integer code (`0..=3`) into [`CommEndpointKind`].
    ///
    /// # Arguments
    ///
    /// * `code` - Raw endpoint mode code.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::InputTerminal,
            2 => Self::IoTerminal,
            3 => Self::OutputDestination,
            _ => Self::InputQueue,
        }
    }

    /// Encodes this endpoint mode into its C-ABI integer code.
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::InputQueue => 0,
            Self::InputTerminal => 1,
            Self::IoTerminal => 2,
            Self::OutputDestination => 3,
        }
    }
}

/// Whether `FROM` sending payload was supplied on `SEND`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommSendPayloadPresence {
    /// `FROM` omitted (`SEND cd-name WITH ...`).
    Omitted,
    /// `FROM identifier` supplied.
    Present,
}

/// Wire encoding of the `WITH` indicator mode on `SEND`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommSendIndWireMode {
    /// Static delimiter code (`0` = none, `1` = `ESI`, `2` = `EMI`, `3` = `EGI`) passed in `ind_val`.
    StaticCode,
    /// Dynamic runtime integer (`WITH identifier`) passed in `ind_val`.
    DynamicVal,
}

/// Runtime `RECEIVE` unit (`MESSAGE` vs `SEGMENT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommReceiveUnitKind {
    /// `RECEIVE ... MESSAGE`.
    Message,
    /// `RECEIVE ... SEGMENT`.
    Segment,
}

/// Outcome returned by [`McsRouterState::execute_receive`] (`0` = error, `1` = with data, `2` = no data).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommReceiveOutcome {
    /// Queue/source status error (e.g. `"20"`); neither `WITH DATA` nor `NO DATA` runs.
    StatusError,
    /// Data delivered into receiving area; run `WITH DATA` imperative branch.
    DeliveredData,
    /// Valid queue contained no complete message/segment; run `NO DATA` imperative branch.
    NoDataAvailable,
}

impl CommReceiveOutcome {
    /// Converts this outcome into its C-ABI `i32` code (`0` = error, `1` = data, `2` = no data).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::StatusError => 0,
            Self::DeliveredData => 1,
            Self::NoDataAvailable => 2,
        }
    }
}

/// Packed `i64` wire descriptor for `coblang_rt_comm_toggle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommToggleWireMeta {
    /// `Enable` vs `Disable`.
    pub action: CommToggleKind,
    /// Endpoint qualifier.
    pub endpoint: CommEndpointKind,
    /// `CD` direction.
    pub cd_dir: CommCdDirKind,
    /// `DESTINATION TABLE OCCURS` capacity (`>= 1`).
    pub dest_occurs: u32,
}

impl CommToggleWireMeta {
    /// Packs this metadata into a single `i64` C-ABI word.
    #[must_use]
    pub fn encode(self) -> i64 {
        let low = (i64::from(self.action.to_abi_code() & 0xF))
            | (i64::from(self.endpoint.to_abi_code() & 0xF) << 4)
            | (i64::from(self.cd_dir.to_abi_code() & 0xF) << 8);
        low | (i64::from(self.dest_occurs) << 32)
    }

    /// Unpacks a C-ABI `i64` word into [`CommToggleWireMeta`].
    ///
    /// # Arguments
    ///
    /// * `word` - Packed `i64` metadata word.
    #[must_use]
    pub fn decode(word: i64) -> Self {
        let low = (word & 0xFFFF) as i32;
        let occ = u32::try_from((word >> 32) & 0x7FFF_FFFF)
            .unwrap_or(1)
            .max(1);
        Self {
            action: CommToggleKind::from_abi_code(low & 0xF),
            endpoint: CommEndpointKind::from_abi_code((low >> 4) & 0xF),
            cd_dir: CommCdDirKind::from_abi_code((low >> 8) & 0xF),
            dest_occurs: occ,
        }
    }
}

/// Packed `i64` wire descriptor for `coblang_rt_comm_send`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommSendWireMeta {
    /// `CD` direction.
    pub cd_dir: CommCdDirKind,
    /// Whether `FROM` payload was provided.
    pub payload: CommSendPayloadPresence,
    /// Static vs dynamic `WITH` indicator mode.
    pub ind_mode: CommSendIndWireMode,
    /// `DESTINATION TABLE OCCURS` capacity (`>= 1`).
    pub dest_occurs: u32,
}

impl CommSendWireMeta {
    /// Packs this metadata into a single `i64` C-ABI word.
    #[must_use]
    pub fn encode(self) -> i64 {
        let p_bit = i64::from(matches!(self.payload, CommSendPayloadPresence::Present));
        let d_bit = i64::from(matches!(self.ind_mode, CommSendIndWireMode::DynamicVal));
        let low = i64::from(self.cd_dir.to_abi_code() & 0xF) | (p_bit << 4) | (d_bit << 5);
        low | (i64::from(self.dest_occurs) << 32)
    }

    /// Unpacks a C-ABI `i64` word into [`CommSendWireMeta`].
    ///
    /// # Arguments
    ///
    /// * `word` - Packed `i64` metadata word.
    #[must_use]
    pub fn decode(word: i64) -> Self {
        let low = (word & 0xFFFF) as i32;
        let occ = u32::try_from((word >> 32) & 0x7FFF_FFFF)
            .unwrap_or(1)
            .max(1);
        Self {
            cd_dir: CommCdDirKind::from_abi_code(low & 0xF),
            payload: if ((low >> 4) & 1) != 0 {
                CommSendPayloadPresence::Present
            } else {
                CommSendPayloadPresence::Omitted
            },
            ind_mode: if ((low >> 5) & 1) != 0 {
                CommSendIndWireMode::DynamicVal
            } else {
                CommSendIndWireMode::StaticCode
            },
            dest_occurs: occ,
        }
    }
}

/// Packed `i64` wire descriptor for `coblang_rt_comm_receive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommReceiveWireMeta {
    /// `CD` direction.
    pub cd_dir: CommCdDirKind,
    /// `true` when `FOR INITIAL` was specified on the `CD`.
    pub is_initial: bool,
    /// `Message` vs `Segment` delivery unit.
    pub unit: CommReceiveUnitKind,
}

impl CommReceiveWireMeta {
    /// Packs this metadata into a single `i64` C-ABI word.
    #[must_use]
    pub fn encode(self) -> i64 {
        let init_bit = i64::from(self.is_initial);
        let unit_bit = i64::from(matches!(self.unit, CommReceiveUnitKind::Segment));
        i64::from(self.cd_dir.to_abi_code() & 0xF) | (init_bit << 4) | (unit_bit << 5)
    }

    /// Unpacks a C-ABI `i64` word into [`CommReceiveWireMeta`].
    ///
    /// # Arguments
    ///
    /// * `word` - Packed `i64` metadata word.
    #[must_use]
    pub const fn decode(word: i64) -> Self {
        let low = (word & 0xFFFF) as i32;
        Self {
            cd_dir: CommCdDirKind::from_abi_code(low & 0xF),
            is_initial: ((low >> 4) & 1) != 0,
            unit: if ((low >> 5) & 1) != 0 {
                CommReceiveUnitKind::Segment
            } else {
                CommReceiveUnitKind::Message
            },
        }
    }
}

/// Single delimited segment inside an MCS queue (`end_key` is `b'1'`=`ESI`, `b'2'`=`EMI`, or `b'3'`=`EGI`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedSegment {
    /// Segment payload bytes (partially consumed from front during short-area `RECEIVE`).
    bytes: Vec<u8>,
    /// Terminal delimiter (`b'1'`, `b'2'`, or `b'3'`).
    end_key: u8,
    /// Originating symbolic source (`<= 12` ASCII chars).
    source: String,
    /// `YYMMDD` timestamp (`6` ASCII digits).
    date_yymmdd: [u8; 6],
    /// `HHMMSSCC` timestamp (`8` ASCII digits).
    time_hhmmsscc: [u8; 8],
}

/// Dequeued `RECEIVE` slice metadata written back into an `INPUT` or `I-O` `CD`.
#[derive(Debug, Clone)]
struct DequeuedCommSlice {
    /// Number of bytes copied into `INTO` buffer (`TEXT LENGTH`).
    xfer_len: usize,
    /// Resulting `END KEY` indicator byte (`'0'`..`'3'`).
    end_key: u8,
    /// Trimmed `SYMBOLIC SOURCE` name.
    src_name: String,
    /// `MESSAGE DATE` (`YYMMDD`).
    date_yymmdd: [u8; 6],
    /// `MESSAGE TIME` (`HHMMSSCC`).
    time_hhmmsscc: [u8; 8],
}

/// Per-queue FIFO state inside [`McsRouterState`].
#[derive(Debug, Clone)]
struct McsQueueEntry {
    /// Whether this input queue or destination is currently enabled.
    enabled: bool,
    /// Optional password protecting `ENABLE` / `DISABLE` on this queue.
    password: Option<String>,
    /// Uncommitted partial bytes sent with indicator `'0'` awaiting `'1'`/`'2'`/`'3'`.
    staging_partial: Vec<u8>,
    /// Uncommitted `ESI` (`'1'`) segments awaiting `EMI` (`'2'`) or `EGI` (`'3'`) completion.
    staging_segments: Vec<QueuedSegment>,
    /// Committed segments belonging to complete (`EMI`/`EGI`-terminated) messages.
    ready: VecDeque<QueuedSegment>,
}

impl Default for McsQueueEntry {
    /// Creates an enabled, password-free MCS queue entry with empty staging and ready queues.
    fn default() -> Self {
        Self {
            enabled: true,
            password: None,
            staging_partial: Vec::new(),
            staging_segments: Vec::new(),
            ready: VecDeque::new(),
        }
    }
}

/// Topology validation policy (`AdHoc` for general programs vs `Cataloged` when `COBLANG_MCS_SEED` is active).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum McsTopologyMode {
    /// Dynamic ad-hoc queues/destinations/terminals created on first valid use.
    #[default]
    AdHoc,
    /// Fixed NIST CCVS-85 queue/destination/terminal catalog.
    Cataloged,
}

/// Pure-Rust in-memory Message Control System (MCS) state attached to `RuntimeContext`.
#[derive(Debug, Default)]
pub struct McsRouterState {
    /// Whether `COBLANG_MCS_SEED` initialization check has already run.
    seed_checked: bool,
    /// Active queue/terminal lookup mode.
    topology: McsTopologyMode,
    /// Input and output queues keyed by 4-part [`QueuePath`].
    queues: BTreeMap<QueuePath, McsQueueEntry>,
    /// Registered terminal names -> `enabled` flag.
    terminals: BTreeMap<String, bool>,
    /// Default input password in `Cataloged` mode.
    default_input_key: Option<String>,
    /// Default output password in `Cataloged` mode.
    default_output_key: Option<String>,
    /// Registered output destination names.
    known_destinations: BTreeSet<String>,
}

impl McsRouterState {
    /// Creates an empty, unseeded [`McsRouterState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            seed_checked: false,
            topology: McsTopologyMode::AdHoc,
            queues: BTreeMap::new(),
            terminals: BTreeMap::new(),
            default_input_key: None,
            default_output_key: None,
            known_destinations: BTreeSet::new(),
        }
    }

    /// Lazily applies `COBLANG_MCS_SEED` (e.g. `"NIST85:CM101M"`) on first MCS operation.
    ///
    /// # Arguments
    ///
    /// * `seed_val` - Optional value of `COBLANG_MCS_SEED`.
    pub fn ensure_seeded(&mut self, seed_val: Option<&str>) {
        if self.seed_checked {
            return;
        }
        self.seed_checked = true;
        if let Some(raw) = seed_val
            && let Some(prog) = raw.trim().strip_prefix("NIST85:")
        {
            self.seed_nist85_profile(prog.trim());
        }
    }

    /// Resets all MCS queues, terminals, and seed state.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Enqueues a single segment (`'0'`..=`'3'`) onto `path` from `source` with `(date, time)`.
    ///
    /// # Arguments
    ///
    /// * `path` - 4-level target queue path.
    /// * `source` - Symbolic source/terminal name.
    /// * `payload` - Segment byte slice.
    /// * `end_key` - Delimiter (`b'0'`, `b'1'`, `b'2'`, or `b'3'`).
    /// * `stamp` - `(YYMMDD, HHMMSSCC)` ASCII timestamps.
    pub fn enqueue_raw_segment(
        &mut self,
        path: QueuePath,
        source: &str,
        payload: &[u8],
        end_key: u8,
        stamp: ([u8; 6], [u8; 8]),
    ) {
        let q = self.queues.entry(path).or_default();
        q.staging_partial.extend_from_slice(payload);
        if end_key == b'0' {
            return;
        }
        let seg_bytes = core::mem::take(&mut q.staging_partial);
        let seg = QueuedSegment {
            bytes: seg_bytes,
            end_key,
            source: trim_cobol_name(source.as_bytes()),
            date_yymmdd: stamp.0,
            time_hhmmsscc: stamp.1,
        };
        if end_key == b'1' {
            q.staging_segments.push(seg);
        } else {
            for prior in q.staging_segments.drain(..) {
                q.ready.push_back(prior);
            }
            q.ready.push_back(seg);
        }
    }

    /// Executes `ENABLE` or `DISABLE` against `cd_buf` and optional `key_bytes`.
    ///
    /// # Arguments
    ///
    /// * `meta` - Unpacked [`CommToggleWireMeta`].
    /// * `cd_buf` - Mutable `01 <cd-name>` storage buffer.
    /// * `key_bytes` - Optional `[WITH] KEY` password slice.
    pub fn execute_toggle(
        &mut self,
        meta: CommToggleWireMeta,
        cd_buf: &mut [u8],
        key_bytes: Option<&[u8]>,
    ) {
        let enable = meta.action == CommToggleKind::Enable;
        match meta.endpoint {
            CommEndpointKind::OutputDestination => {
                self.toggle_output_cd(enable, meta.dest_occurs, cd_buf, key_bytes);
            }
            CommEndpointKind::InputTerminal | CommEndpointKind::IoTerminal => {
                self.toggle_terminal_cd(enable, meta.cd_dir, cd_buf, key_bytes);
            }
            CommEndpointKind::InputQueue => {
                self.toggle_input_queue_cd(enable, cd_buf, key_bytes);
            }
        }
    }

    /// Executes `ENABLE` / `DISABLE INPUT cd-name` (queue level).
    ///
    /// # Arguments
    ///
    /// * `enable` - `true` for `ENABLE`, `false` for `DISABLE`.
    /// * `cd_buf` - `87`-byte input `CD` buffer.
    /// * `key_bytes` - Optional password slice.
    fn toggle_input_queue_cd(&mut self, enable: bool, cd_buf: &mut [u8], key_bytes: Option<&[u8]>) {
        let path = read_input_queue_path(cd_buf);
        if !self.is_valid_input_queue_path(&path) {
            write_cd_status(CommCdDirKind::Input, cd_buf, *b"20");
            return;
        }
        let given_key = key_bytes.map(trim_cobol_name);
        if !self.verify_input_password(&path, given_key.as_deref()) {
            write_cd_status(CommCdDirKind::Input, cd_buf, *b"40");
            return;
        }
        let matched = self.matching_queue_keys(&path);
        if matched.is_empty() {
            let entry = self.queues.entry(path).or_default();
            entry.enabled = enable;
            if let Some(k) = given_key.filter(|s| !s.is_empty()) {
                entry.password = Some(k);
            }
        } else {
            let depth = queue_filter_depth(&path);
            for (k, q) in &mut self.queues {
                if queue_prefix_eq(&path, k, depth) {
                    q.enabled = enable;
                }
            }
        }
        write_cd_status(CommCdDirKind::Input, cd_buf, *b"00");
    }

    /// Executes `ENABLE` / `DISABLE {INPUT | I-O} TERMINAL cd-name`.
    ///
    /// # Arguments
    ///
    /// * `enable` - `true` for `ENABLE`, `false` for `DISABLE`.
    /// * `cd_dir` - `Input` vs `Io` descriptor layout.
    /// * `cd_buf` - `CD` storage buffer.
    /// * `key_bytes` - Optional password slice.
    fn toggle_terminal_cd(
        &mut self,
        enable: bool,
        cd_dir: CommCdDirKind,
        cd_buf: &mut [u8],
        key_bytes: Option<&[u8]>,
    ) {
        let given_key = key_bytes.map(trim_cobol_name);
        let empty_path = [String::new(), String::new(), String::new(), String::new()];
        if !self.verify_input_password(&empty_path, given_key.as_deref()) {
            write_cd_status(cd_dir, cd_buf, *b"40");
            return;
        }
        let term = if cd_dir == CommCdDirKind::Io {
            trim_cobol_name(cd_buf.get(14..26).unwrap_or(&[]))
        } else {
            trim_cobol_name(cd_buf.get(62..74).unwrap_or(&[]))
        };
        let valid_term = !term.is_empty()
            && term != "GARBAGE"
            && (self.topology == McsTopologyMode::AdHoc || self.terminals.contains_key(&term));
        if !valid_term {
            write_cd_status(cd_dir, cd_buf, *b"21");
            return;
        }
        self.terminals.insert(term, enable);
        write_cd_status(cd_dir, cd_buf, *b"00");
    }

    /// Executes `ENABLE` / `DISABLE OUTPUT cd-name`.
    ///
    /// # Arguments
    ///
    /// * `enable` - `true` for `ENABLE`, `false` for `DISABLE`.
    /// * `dest_occurs` - Maximum `DESTINATION TABLE OCCURS` count (`>= 1`).
    /// * `cd_buf` - Output `CD` storage buffer.
    /// * `key_bytes` - Optional password slice.
    fn toggle_output_cd(
        &mut self,
        enable: bool,
        dest_occurs: u32,
        cd_buf: &mut [u8],
        key_bytes: Option<&[u8]>,
    ) {
        clear_output_error_keys(cd_buf, dest_occurs);
        let given_key = key_bytes.map(trim_cobol_name);
        let dest0 = read_output_dest_name(cd_buf, 0);
        if !self.verify_output_password(&dest0, given_key.as_deref()) {
            write_cd_status(CommCdDirKind::Output, cd_buf, *b"40");
            return;
        }
        let req_count = parse_ascii_u32(cd_buf.get(0..4).unwrap_or(&[]));
        if req_count == 0 || req_count > dest_occurs {
            write_cd_status(CommCdDirKind::Output, cd_buf, *b"30");
            return;
        }
        let mut any_unknown = false;
        for idx in 0..(req_count as usize) {
            let dest = read_output_dest_name(cd_buf, idx);
            if self.is_valid_destination(&dest) {
                let q = self.queues.entry(single_queue_path(&dest)).or_default();
                q.enabled = enable;
                if let Some(k) = given_key.as_ref().filter(|s| !s.is_empty()) {
                    q.password = Some(k.clone());
                }
            } else {
                set_output_error_key(cd_buf, idx, b'1');
                any_unknown = true;
            }
        }
        let code = if any_unknown { *b"20" } else { *b"00" };
        write_cd_status(CommCdDirKind::Output, cd_buf, code);
    }

    /// Executes `SEND` through an `OUTPUT` or `I-O` `CD`.
    ///
    /// # Arguments
    ///
    /// * `meta` - Unpacked [`CommSendWireMeta`].
    /// * `cd_buf` - Mutable `CD` storage buffer.
    /// * `from_bytes` - Optional `FROM` source buffer.
    /// * `ind_val` - Delimiter code (`0..=3` for static or evaluated dynamic `WITH` indicator).
    /// * `stamp` - `(YYMMDD, HHMMSSCC)` current runtime timestamps.
    pub fn execute_send(
        &mut self,
        meta: CommSendWireMeta,
        cd_buf: &mut [u8],
        from_bytes: Option<&[u8]>,
        ind_val: i32,
        stamp: ([u8; 6], [u8; 8]),
    ) {
        let Some(end_key) = (match ind_val {
            0 => Some(b'0'),
            1 => Some(b'1'),
            2 => Some(b'2'),
            3 => Some(b'3'),
            _ => None,
        }) else {
            write_cd_status(meta.cd_dir, cd_buf, *b"60");
            return;
        };
        if meta.cd_dir == CommCdDirKind::Io {
            self.execute_io_send(cd_buf, from_bytes, end_key, stamp);
            return;
        }
        clear_output_error_keys(cd_buf, meta.dest_occurs);
        let dest_count = parse_ascii_u32(cd_buf.get(0..4).unwrap_or(&[]));
        if dest_count == 0 || dest_count > meta.dest_occurs {
            write_cd_status(CommCdDirKind::Output, cd_buf, *b"30");
            return;
        }
        let text_len = parse_ascii_u32(cd_buf.get(4..8).unwrap_or(&[])) as usize;
        let payload_slice: &[u8] =
            if let (CommSendPayloadPresence::Present, Some(src)) = (meta.payload, from_bytes) {
                if text_len > src.len() {
                    write_cd_status(CommCdDirKind::Output, cd_buf, *b"50");
                    return;
                }
                if text_len == 0 {
                    write_cd_status(CommCdDirKind::Output, cd_buf, *b"60");
                    return;
                }
                src.get(..text_len).unwrap_or(&[])
            } else {
                if text_len != 0 || end_key == b'0' {
                    write_cd_status(CommCdDirKind::Output, cd_buf, *b"60");
                    return;
                }
                &[]
            };
        let mut any_unknown = false;
        let mut any_disabled = false;
        for idx in 0..(dest_count as usize) {
            let dest = read_output_dest_name(cd_buf, idx);
            if self.is_valid_destination(&dest) {
                let path = single_queue_path(&dest);
                let is_en = self.queues.get(&path).is_none_or(|q| q.enabled);
                if !is_en {
                    any_disabled = true;
                }
                self.enqueue_raw_segment(path, "LOCAL", payload_slice, end_key, stamp);
            } else {
                set_output_error_key(cd_buf, idx, b'1');
                any_unknown = true;
            }
        }
        let status = if any_unknown {
            *b"20"
        } else if any_disabled {
            *b"10"
        } else {
            *b"00"
        };
        write_cd_status(CommCdDirKind::Output, cd_buf, status);
    }

    /// Executes `SEND` on an `I-O` `CD` (`33`-byte layout).
    ///
    /// # Arguments
    ///
    /// * `cd_buf` - `33`-byte `I-O` `CD` buffer.
    /// * `from_bytes` - Optional `FROM` source buffer.
    /// * `end_key` - Validated `'0'..'3'` delimiter byte.
    /// * `stamp` - `(YYMMDD, HHMMSSCC)` timestamps.
    fn execute_io_send(
        &mut self,
        cd_buf: &mut [u8],
        from_bytes: Option<&[u8]>,
        end_key: u8,
        stamp: ([u8; 6], [u8; 8]),
    ) {
        let term = trim_cobol_name(cd_buf.get(14..26).unwrap_or(&[]));
        if term.is_empty() || term == "GARBAGE" {
            write_cd_status(CommCdDirKind::Io, cd_buf, *b"20");
            return;
        }
        let text_len = parse_ascii_u32(cd_buf.get(26..30).unwrap_or(&[])) as usize;
        let slice = match from_bytes {
            Some(src) if text_len > src.len() => {
                write_cd_status(CommCdDirKind::Io, cd_buf, *b"50");
                return;
            }
            Some(_) if text_len == 0 => {
                write_cd_status(CommCdDirKind::Io, cd_buf, *b"60");
                return;
            }
            Some(src) => src.get(..text_len).unwrap_or(&[]),
            None if text_len != 0 || end_key == b'0' => {
                write_cd_status(CommCdDirKind::Io, cd_buf, *b"60");
                return;
            }
            None => &[],
        };
        self.enqueue_raw_segment(single_queue_path(&term), &term, slice, end_key, stamp);
        write_cd_status(CommCdDirKind::Io, cd_buf, *b"00");
    }

    /// Executes `RECEIVE` into `into_buf`, updating `cd_buf` and returning [`CommReceiveOutcome`].
    ///
    /// # Arguments
    ///
    /// * `meta` - Unpacked [`CommReceiveWireMeta`].
    /// * `cd_buf` - Mutable `CD` storage buffer.
    /// * `into_buf` - Mutable receiving area (`INTO identifier`).
    pub fn execute_receive(
        &mut self,
        meta: CommReceiveWireMeta,
        cd_buf: &mut [u8],
        into_buf: &mut [u8],
    ) -> CommReceiveOutcome {
        if meta.cd_dir == CommCdDirKind::Io {
            return self.execute_io_receive(meta.unit, cd_buf, into_buf);
        }
        let mut req_path = read_input_queue_path(cd_buf);
        if meta.is_initial
            && req_path[0].is_empty()
            && let Some(first_q) = self
                .queues
                .iter()
                .find(|(_, q)| !q.ready.is_empty())
                .or_else(|| self.queues.iter().next())
                .map(|(k, _)| k.clone())
        {
            write_input_queue_path(cd_buf, &first_q);
            req_path = first_q;
        }
        if !self.is_valid_input_queue_path(&req_path) {
            write_cd_status(CommCdDirKind::Input, cd_buf, *b"20");
            return CommReceiveOutcome::StatusError;
        }
        for matched_key in self.matching_queue_keys(&req_path) {
            if let Some(deq) = self.dequeue_into_buffer(&matched_key, meta.unit, into_buf) {
                write_input_queue_path(cd_buf, &matched_key);
                write_fixed_bytes(cd_buf.get_mut(48..54).unwrap_or(&mut []), &deq.date_yymmdd);
                write_fixed_bytes(
                    cd_buf.get_mut(54..62).unwrap_or(&mut []),
                    &deq.time_hhmmsscc,
                );
                write_padded_name(cd_buf.get_mut(62..74).unwrap_or(&mut []), &deq.src_name);
                write_ascii_digits(
                    cd_buf.get_mut(74..78).unwrap_or(&mut []),
                    deq.xfer_len as u64,
                );
                if let Some(ek) = cd_buf.get_mut(78) {
                    *ek = deq.end_key;
                }
                write_cd_status(CommCdDirKind::Input, cd_buf, *b"00");
                return CommReceiveOutcome::DeliveredData;
            }
        }
        write_ascii_digits(cd_buf.get_mut(74..78).unwrap_or(&mut []), 0);
        write_cd_status(CommCdDirKind::Input, cd_buf, *b"00");
        CommReceiveOutcome::NoDataAvailable
    }

    /// Executes `RECEIVE` on a `33`-byte `I-O` `CD`.
    ///
    /// # Arguments
    ///
    /// * `unit` - `Message` vs `Segment`.
    /// * `cd_buf` - `33`-byte `I-O` `CD` buffer.
    /// * `into_buf` - Target receiving area.
    fn execute_io_receive(
        &mut self,
        unit: CommReceiveUnitKind,
        cd_buf: &mut [u8],
        into_buf: &mut [u8],
    ) -> CommReceiveOutcome {
        let term = trim_cobol_name(cd_buf.get(14..26).unwrap_or(&[]));
        if term.is_empty() || term == "GARBAGE" {
            write_cd_status(CommCdDirKind::Io, cd_buf, *b"20");
            return CommReceiveOutcome::StatusError;
        }
        let key = single_queue_path(&term);
        let Some(deq) = self.dequeue_into_buffer(&key, unit, into_buf) else {
            write_ascii_digits(cd_buf.get_mut(26..30).unwrap_or(&mut []), 0);
            write_cd_status(CommCdDirKind::Io, cd_buf, *b"00");
            return CommReceiveOutcome::NoDataAvailable;
        };
        write_fixed_bytes(cd_buf.get_mut(0..6).unwrap_or(&mut []), &deq.date_yymmdd);
        write_fixed_bytes(cd_buf.get_mut(6..14).unwrap_or(&mut []), &deq.time_hhmmsscc);
        write_padded_name(cd_buf.get_mut(14..26).unwrap_or(&mut []), &deq.src_name);
        write_ascii_digits(
            cd_buf.get_mut(26..30).unwrap_or(&mut []),
            deq.xfer_len as u64,
        );
        if let Some(ek) = cd_buf.get_mut(30) {
            *ek = deq.end_key;
        }
        write_cd_status(CommCdDirKind::Io, cd_buf, *b"00");
        CommReceiveOutcome::DeliveredData
    }

    /// Dequeues or slices the front message/segment of `queue_key` into `into_buf`.
    ///
    /// # Arguments
    ///
    /// * `queue_key` - Exact 4-part [`QueuePath`].
    /// * `unit` - `Message` (coalesces `ESI` `'1'`) vs `Segment`.
    /// * `into_buf` - Destination buffer.
    fn dequeue_into_buffer(
        &mut self,
        queue_key: &QueuePath,
        unit: CommReceiveUnitKind,
        into_buf: &mut [u8],
    ) -> Option<DequeuedCommSlice> {
        let q = self.queues.get_mut(queue_key)?;
        if unit == CommReceiveUnitKind::Message {
            coalesce_front_message_segments(&mut q.ready);
        }
        let mut front = q.ready.pop_front()?;
        let (src_name, date_yymmdd, time_hhmmsscc) =
            (front.source.clone(), front.date_yymmdd, front.time_hhmmsscc);
        let cap = into_buf.len();
        if front.bytes.len() > cap {
            let head = front.bytes.get(..cap).unwrap_or(&[]);
            write_fixed_bytes(into_buf, head);
            front.bytes.drain(..cap);
            q.ready.push_front(front);
            Some(DequeuedCommSlice {
                xfer_len: cap,
                end_key: b'0',
                src_name,
                date_yymmdd,
                time_hhmmsscc,
            })
        } else {
            let n = front.bytes.len();
            into_buf.fill(b' ');
            into_buf
                .get_mut(..n)
                .unwrap_or(&mut [])
                .copy_from_slice(&front.bytes);
            Some(DequeuedCommSlice {
                xfer_len: n,
                end_key: front.end_key,
                src_name,
                date_yymmdd,
                time_hhmmsscc,
            })
        }
    }

    /// Executes `PURGE cd-name`, clearing uncommitted partial/staged segments on `cd_buf`.
    ///
    /// # Arguments
    ///
    /// * `cd_dir` - `CD` direction.
    /// * `dest_occurs` - Output `DESTINATION TABLE` capacity (`>= 1`).
    /// * `cd_buf` - Mutable `CD` buffer.
    pub fn execute_purge(&mut self, cd_dir: CommCdDirKind, dest_occurs: u32, cd_buf: &mut [u8]) {
        match cd_dir {
            CommCdDirKind::Output => {
                clear_output_error_keys(cd_buf, dest_occurs);
                let cnt = parse_ascii_u32(cd_buf.get(0..4).unwrap_or(&[])).min(dest_occurs);
                for idx in 0..(cnt as usize) {
                    let dest = read_output_dest_name(cd_buf, idx);
                    if let Some(q) = self.queues.get_mut(&single_queue_path(&dest)) {
                        q.staging_partial.clear();
                        q.staging_segments.clear();
                    }
                }
                write_cd_status(CommCdDirKind::Output, cd_buf, *b"00");
            }
            CommCdDirKind::Input => {
                let path = read_input_queue_path(cd_buf);
                let depth = queue_filter_depth(&path);
                for (k, q) in &mut self.queues {
                    if queue_prefix_eq(&path, k, depth) {
                        q.staging_partial.clear();
                        q.staging_segments.clear();
                        q.ready.clear();
                    }
                }
                write_cd_status(CommCdDirKind::Input, cd_buf, *b"00");
            }
            CommCdDirKind::Io => {
                let term = trim_cobol_name(cd_buf.get(14..26).unwrap_or(&[]));
                if let Some(q) = self.queues.get_mut(&single_queue_path(&term)) {
                    q.staging_partial.clear();
                    q.staging_segments.clear();
                }
                write_cd_status(CommCdDirKind::Io, cd_buf, *b"00");
            }
        }
    }

    /// Executes `ACCEPT cd-name [MESSAGE] COUNT` on an `87`-byte input `CD`.
    ///
    /// # Arguments
    ///
    /// * `is_initial` - `true` when `CD` was declared `FOR INITIAL INPUT`.
    /// * `cd_buf` - Mutable `87`-byte input `CD` buffer.
    pub fn execute_message_count(&mut self, is_initial: bool, cd_buf: &mut [u8]) {
        let mut path = read_input_queue_path(cd_buf);
        if is_initial
            && path[0].is_empty()
            && let Some(first_q) = self.queues.keys().next().cloned()
        {
            write_input_queue_path(cd_buf, &first_q);
            path = first_q;
        }
        if !self.is_valid_input_queue_path(&path) {
            write_cd_status(CommCdDirKind::Input, cd_buf, *b"20");
            return;
        }
        let mut total_msgs: u64 = 0;
        let depth = queue_filter_depth(&path);
        for (k, q) in &self.queues {
            if queue_prefix_eq(&path, k, depth) {
                let count = q
                    .ready
                    .iter()
                    .filter(|s| matches!(s.end_key, b'2' | b'3'))
                    .count() as u64;
                total_msgs = total_msgs.saturating_add(count);
            }
        }
        write_ascii_digits(cd_buf.get_mut(81..87).unwrap_or(&mut []), total_msgs);
        write_cd_status(CommCdDirKind::Input, cd_buf, *b"00");
    }

    /// Returns sorted [`QueuePath`] keys matching `req` under ANSI trailing-blank hierarchy rules.
    ///
    /// # Arguments
    ///
    /// * `req` - Requested 4-part queue filter.
    #[must_use]
    fn matching_queue_keys(&self, req: &QueuePath) -> Vec<QueuePath> {
        let depth = queue_filter_depth(req);
        self.queues
            .keys()
            .filter(|cand| queue_prefix_eq(req, cand, depth))
            .cloned()
            .collect()
    }

    /// Checks whether `req` names a valid input queue/sub-queue hierarchy.
    ///
    /// # Arguments
    ///
    /// * `req` - Requested 4-part queue filter.
    #[must_use]
    fn is_valid_input_queue_path(&self, req: &QueuePath) -> bool {
        if req[0].is_empty() || req.iter().any(|s| s == "GARBAGE" || s == "DUMMYNAME") {
            return false;
        }
        match self.topology {
            McsTopologyMode::AdHoc => {
                let has_sub = req.iter().skip(1).any(|s| !s.is_empty());
                !has_sub || !self.matching_queue_keys(req).is_empty()
            }
            McsTopologyMode::Cataloged => !self.matching_queue_keys(req).is_empty(),
        }
    }

    /// Checks whether `dest` names a valid output destination.
    ///
    /// # Arguments
    ///
    /// * `dest` - Trimmed symbolic destination name.
    #[must_use]
    fn is_valid_destination(&self, dest: &str) -> bool {
        if dest.is_empty() || dest == "GARBAGE" || dest == "DUMMYNAME" {
            return false;
        }
        match self.topology {
            McsTopologyMode::AdHoc => true,
            McsTopologyMode::Cataloged => self.known_destinations.contains(dest),
        }
    }

    /// Validates an optional `ENABLE`/`DISABLE INPUT` password against `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - Target queue path.
    /// * `given` - Optional supplied password.
    #[must_use]
    fn verify_input_password(&self, path: &QueuePath, given: Option<&str>) -> bool {
        let Some(pw) = given else {
            return true;
        };
        if let Some(expected) = self.queues.get(path).and_then(|q| q.password.as_deref()) {
            return pw == expected;
        }
        self.default_input_key
            .as_deref()
            .is_none_or(|def| pw == def)
    }

    /// Validates an optional `ENABLE`/`DISABLE OUTPUT` password against `dest`.
    ///
    /// # Arguments
    ///
    /// * `dest` - First symbolic destination name.
    /// * `given` - Optional supplied password.
    #[must_use]
    fn verify_output_password(&self, dest: &str, given: Option<&str>) -> bool {
        let Some(pw) = given else {
            return true;
        };
        let path = single_queue_path(dest);
        if let Some(expected) = self.queues.get(&path).and_then(|q| q.password.as_deref()) {
            return pw == expected;
        }
        self.default_output_key
            .as_deref()
            .is_none_or(|def| pw == def)
    }

    /// Registers the standard NIST CCVS-85 `CM` topology and pre-seeds test messages for `prog`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Uppercase 6-character NIST program stem (e.g. `"CM101M"`).
    fn seed_nist85_profile(&mut self, prog: &str) {
        self.topology = McsTopologyMode::Cataloged;
        self.default_input_key = Some(String::from("INPUTKEY1"));
        self.default_output_key = Some(String::from("OUTPUTKEY1"));
        for t in ["TERM1", "TERM2"] {
            self.terminals.insert(String::from(t), true);
        }
        for (d, pw) in [
            ("OUTPUTQUEUE1", "OUTPUTKEY1"),
            ("OUTPUTQUEUE2", "OUTPUTKEY2"),
        ] {
            self.known_destinations.insert(String::from(d));
            let q = self.queues.entry(single_queue_path(d)).or_default();
            q.password = Some(String::from(pw));
        }
        for (iq, pw) in [("INPUTQUEUE1", "INPUTKEY1"), ("INPUTQUEUE2", "INPUTKEY2")] {
            let q = self.queues.entry(single_queue_path(iq)).or_default();
            q.password = Some(String::from(pw));
        }
        self.seed_nist85_program_messages(prog);
    }

    /// Populates per-program inbound test messages for NIST CCVS-85 `CM101M`..`CM202M`.
    ///
    /// # Arguments
    ///
    /// * `prog` - Uppercase 6-character NIST program stem.
    fn seed_nist85_program_messages(&mut self, prog: &str) {
        let stamp = (*b"260615", *b"01000000");
        let iq1 = single_queue_path("INPUTQUEUE1");
        let iq2 = single_queue_path("INPUTQUEUE2");
        match prog {
            "CM101M" => {
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"HELLO NIST CM101M", b'2', stamp);
                self.enqueue_raw_segment(iq1, "TERM1", b"KILL", b'3', stamp);
            }
            "CM103M" => {
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"ECHO TEST LINE", b'2', stamp);
                self.enqueue_raw_segment(iq1, "TERM1", b"KILL", b'2', stamp);
            }
            "CM104M" => {
                self.enqueue_raw_segment(iq1, "TERM1", b"MSG FROM INQUE 1", b'2', stamp);
                self.enqueue_raw_segment(iq2, "TERM2", b"KILL", b'2', stamp);
            }
            "CM105M" => {
                for (path, tag) in [
                    (
                        [
                            String::from("QUEUE1"),
                            String::from("SUBQ1"),
                            String::from("SUBQ2"),
                            String::from("SUBQ3"),
                        ],
                        b"PPPP MESSAGE" as &[u8],
                    ),
                    (
                        [
                            String::from("QUEUE2"),
                            String::from("SUBQ1"),
                            String::from("SUBQ2"),
                            String::new(),
                        ],
                        b"PPPS MESSAGE",
                    ),
                    (
                        [
                            String::from("QUEUE3"),
                            String::from("SUBQ1"),
                            String::new(),
                            String::from("SUBQ3"),
                        ],
                        b"PPSP MESSAGE",
                    ),
                    (
                        [
                            String::from("QUEUE4"),
                            String::new(),
                            String::from("SUBQ2"),
                            String::from("SUBQ3"),
                        ],
                        b"PSPP MESSAGE",
                    ),
                ] {
                    self.queues.entry(path.clone()).or_default().password =
                        Some(String::from("INPUTKEY1"));
                    for _ in 0..10 {
                        self.enqueue_raw_segment(path.clone(), "TERM1", tag, b'2', stamp);
                    }
                }
            }
            "CM201M" => {
                self.enqueue_raw_segment(iq1, "TERM1", b"INITIAL INPUT PAYLOAD", b'2', stamp);
            }
            "CM202M" => {
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"AB", b'1', stamp);
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"CD", b'2', stamp);
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"XY", b'1', stamp);
                self.enqueue_raw_segment(iq1.clone(), "TERM1", b"SEG-END-MSG", b'2', stamp);
                self.enqueue_raw_segment(iq1, "TERM2", b"SEG-END-GRP", b'3', stamp);
            }
            _ => {}
        }
    }
}

/// Computes the active prefix length (`1..=4`) of a 4-part [`QueuePath`] filter.
///
/// # Arguments
///
/// * `req` - Requested 4-part queue filter.
#[must_use]
fn queue_filter_depth(req: &QueuePath) -> usize {
    req.iter().rposition(|s| !s.is_empty()).unwrap_or(0) + 1
}

/// Checks whether `cand` matches `req` across the first `depth` queue hierarchy levels.
///
/// # Arguments
///
/// * `req` - Requested 4-part queue filter.
/// * `cand` - Candidate registered queue key.
/// * `depth` - Active hierarchy prefix length (`1..=4`).
#[must_use]
fn queue_prefix_eq(req: &QueuePath, cand: &QueuePath, depth: usize) -> bool {
    req.iter().zip(cand.iter()).take(depth).all(|(r, c)| r == c)
}

/// Coalesces leading `ESI` (`b'1'`) segments at the front of `ready` into the following `EMI`/`EGI` segment.
///
/// # Arguments
///
/// * `ready` - Mutable queue of committed [`QueuedSegment`] items.
fn coalesce_front_message_segments(ready: &mut VecDeque<QueuedSegment>) {
    let mut acc_bytes = Vec::new();
    let mut first_meta: Option<(String, [u8; 6], [u8; 8])> = None;
    while let Some(mut seg) = ready.pop_front() {
        if seg.end_key != b'1' {
            if let Some((src, d, t)) = first_meta {
                acc_bytes.extend_from_slice(&seg.bytes);
                seg.bytes = acc_bytes;
                seg.source = src;
                seg.date_yymmdd = d;
                seg.time_hhmmsscc = t;
            }
            ready.push_front(seg);
            return;
        }
        if first_meta.is_none() {
            first_meta = Some((seg.source, seg.date_yymmdd, seg.time_hhmmsscc));
        }
        acc_bytes.extend_from_slice(&seg.bytes);
    }
}

/// Constructs a 4-level [`QueuePath`] with `name` in slot `0` and empty sub-queues.
///
/// # Arguments
///
/// * `name` - Primary symbolic queue or destination name.
#[must_use]
fn single_queue_path(name: &str) -> QueuePath {
    [
        String::from(name),
        String::new(),
        String::new(),
        String::new(),
    ]
}

/// Trims trailing spaces and NUL bytes from a fixed-length COBOL symbolic name slice.
///
/// # Arguments
///
/// * `raw` - Raw COBOL character field bytes.
#[must_use]
fn trim_cobol_name(raw: &[u8]) -> String {
    let trimmed_end = raw
        .iter()
        .rposition(|&b| b != b' ' && b != 0)
        .map_or(0, |i| i + 1);
    String::from_utf8_lossy(raw.get(..trimmed_end).unwrap_or(&[])).into_owned()
}

/// Reads `(QUEUE, SUB-QUEUE-1..3)` (`4 * 12` bytes at `0..48`) from an `87`-byte input `CD`.
///
/// # Arguments
///
/// * `cd_buf` - Input `CD` storage slice.
#[must_use]
fn read_input_queue_path(cd_buf: &[u8]) -> QueuePath {
    [
        trim_cobol_name(cd_buf.get(0..12).unwrap_or(&[])),
        trim_cobol_name(cd_buf.get(12..24).unwrap_or(&[])),
        trim_cobol_name(cd_buf.get(24..36).unwrap_or(&[])),
        trim_cobol_name(cd_buf.get(36..48).unwrap_or(&[])),
    ]
}

/// Writes `(QUEUE, SUB-QUEUE-1..3)` (`4 * 12` space-padded fields) into `cd_buf[0..48]`.
///
/// # Arguments
///
/// * `cd_buf` - Mutable input `CD` storage slice.
/// * `path` - 4-level queue path to store.
fn write_input_queue_path(cd_buf: &mut [u8], path: &QueuePath) {
    for (idx, part) in path.iter().enumerate() {
        let start = idx * 12;
        if let Some(slot) = cd_buf.get_mut(start..start + 12) {
            write_padded_name(slot, part);
        }
    }
}

/// Reads `SYMBOLIC DESTINATION (idx + 1)` (`12` bytes at `10 + 13*idx + 1`) from an output `CD`.
///
/// # Arguments
///
/// * `cd_buf` - Output `CD` storage slice.
/// * `idx` - Zero-based destination table index.
#[must_use]
fn read_output_dest_name(cd_buf: &[u8], idx: usize) -> String {
    let base = 10 + idx.saturating_mul(13) + 1;
    trim_cobol_name(cd_buf.get(base..base + 12).unwrap_or(&[]))
}

/// Resets all `1..=dest_occurs` `ERROR KEY` bytes (`10 + 13*idx`) to `b'0'`.
///
/// # Arguments
///
/// * `cd_buf` - Mutable output `CD` storage slice.
/// * `dest_occurs` - Table occurrence capacity.
fn clear_output_error_keys(cd_buf: &mut [u8], dest_occurs: u32) {
    for idx in 0..(dest_occurs as usize) {
        set_output_error_key(cd_buf, idx, b'0');
    }
}

/// Writes `val` (`b'0'` or `b'1'`) into `ERROR KEY (idx + 1)` (`10 + 13*idx`) of an output `CD`.
///
/// # Arguments
///
/// * `cd_buf` - Mutable output `CD` storage slice.
/// * `idx` - Zero-based destination table index.
/// * `val` - Error indicator byte.
fn set_output_error_key(cd_buf: &mut [u8], idx: usize, val: u8) {
    if let Some(slot) = cd_buf.get_mut(10 + idx.saturating_mul(13)) {
        *slot = val;
    }
}

/// Writes a 2-byte `STATUS KEY` into `cd_buf` according to `cd_dir` (`79..81`, `8..10`, or `31..33`).
///
/// # Arguments
///
/// * `cd_dir` - `Input`, `Output`, or `Io` `CD` layout.
/// * `cd_buf` - Mutable `CD` buffer.
/// * `code` - 2-byte ASCII status code (e.g. `*b"00"`, `*b"20"`).
fn write_cd_status(cd_dir: CommCdDirKind, cd_buf: &mut [u8], code: [u8; 2]) {
    let range = match cd_dir {
        CommCdDirKind::Input => 79..81,
        CommCdDirKind::Output => 8..10,
        CommCdDirKind::Io => 31..33,
    };
    write_fixed_bytes(cd_buf.get_mut(range).unwrap_or(&mut []), &code);
}

/// Parses an unsigned ASCII zoned-decimal integer (`PIC 9(4)`) from `raw`, treating spaces/non-digits as `0`.
///
/// # Arguments
///
/// * `raw` - Raw ASCII digit slice.
#[must_use]
fn parse_ascii_u32(raw: &[u8]) -> u32 {
    let mut acc: u32 = 0;
    for &b in raw {
        let digit = if b.is_ascii_digit() {
            u32::from(b - b'0')
        } else if (0x30..=0x39).contains(&(b & 0x3F)) {
            u32::from((b & 0x0F) % 10)
        } else {
            0
        };
        acc = acc.saturating_mul(10).saturating_add(digit);
    }
    acc
}

/// Formats `val` right-aligned with leading `'0'` digits into `dst`.
///
/// # Arguments
///
/// * `dst` - Target numeric `PIC 9(n)` byte slice.
/// * `val` - Unsigned integer value.
fn write_ascii_digits(dst: &mut [u8], mut val: u64) {
    for slot in dst.iter_mut().rev() {
        *slot = b'0' + u8::try_from(val % 10).unwrap_or(0);
        val /= 10;
    }
}

/// Writes `name` left-aligned and space-padded into `dst`.
///
/// # Arguments
///
/// * `dst` - Target alphanumeric byte slice.
/// * `name` - Source UTF-8 symbolic name.
fn write_padded_name(dst: &mut [u8], name: &str) {
    dst.fill(b' ');
    write_fixed_bytes(dst, name.as_bytes());
}

/// Copies `src` into `dst` up to `dst.len().min(src.len())`.
///
/// # Arguments
///
/// * `dst` - Destination byte slice.
/// * `src` - Source byte slice.
fn write_fixed_bytes(dst: &mut [u8], src: &[u8]) {
    let n = dst.len().min(src.len());
    dst.get_mut(..n)
        .unwrap_or(&mut [])
        .copy_from_slice(src.get(..n).unwrap_or(&[]));
}
