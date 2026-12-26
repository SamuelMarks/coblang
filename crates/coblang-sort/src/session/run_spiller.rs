//! Cohesive `run_spiller` submodule for `session`.

use super::{
    HeapNode, KWayMergeCursor, MergeHeap, RecordArena, RecordLengthBounds, SPILL_MAGIC,
    SortSession, SortSessionConfig, SortSessionState, SpillRunReader, SpillStoragePolicy,
};
use crate::comparator::SortComparator;
use coblang_common::{CoblangError, Result};
use core::cmp::Ordering;
use std::fs::{self};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

impl SortSession {
    /// Closes the session cleanly, removing any remaining spill files and transitioning non-aborted sessions to [`SortSessionState::Completed`].
    pub fn close(&mut self) {
        self.in_memory_arena = RecordArena::new();
        self.active_merge_arena = None;
        self.cleanup_spill_artifacts();
        if self.state != SortSessionState::Aborted {
            self.state = SortSessionState::Completed;
        }
    }

    /// Returns a reference to the session's [`SortComparator`].
    #[must_use]
    pub const fn comparator(&self) -> &SortComparator {
        &self.comparator
    }

    /// Returns a reference to the session's [`SortSessionConfig`].
    #[must_use]
    pub const fn config(&self) -> &SortSessionConfig {
        &self.config
    }

    /// Returns the number of external spill / merge run files written during input ingestion.
    #[must_use]
    pub const fn spilled_run_count(&self) -> usize {
        self.total_spilled_runs
    }

    /// Returns the unique temporary directory path assigned to this session for spill files.
    #[must_use]
    pub fn session_spill_dir(&self) -> &Path {
        &self.session_dir
    }

    /// Returns the file path that will be used for the next allocated spill run (`run-XXXXXX.spill`).
    #[must_use]
    pub fn next_spill_file_path(&self) -> PathBuf {
        self.session_dir
            .join(format!("run-{:06}.spill", self.next_run_id))
    }

    /// Returns `true` when the session is in [`SortSessionState::AcceptingInput`] with zero records buffered yet.
    #[must_use]
    pub const fn can_reserve_input(&self) -> bool {
        matches!(self.state, SortSessionState::AcceptingInput) && self.in_memory_arena.is_empty()
    }

    /// Pre-reserves exact in-memory arena capacity (clamped to `COB_SORT_MEMORY`) from a known `USING` file size.
    ///
    /// # Arguments
    ///
    /// * `file_bytes` - Known physical input file byte length.
    pub fn reserve_for_input_bytes(&mut self, file_bytes: u64) {
        if !self.can_reserve_input() || file_bytes == 0 {
            return;
        }
        let ceiling = self.config.memory_limit.as_bytes().min(u32::MAX as usize);
        let est_payload = usize::try_from(file_bytes).unwrap_or(ceiling).min(ceiling);
        let avg_rec = self.config.record_bounds.min_bytes().max(1);
        let est_entries = (est_payload / avg_rec).saturating_add(16);
        self.in_memory_arena.reserve_exact(est_payload, est_entries);
    }

    /// Releases a single unsorted `SD` record into a `SORT` session (`RELEASE` verb).
    ///
    /// Automatically sorts and spills the current in-memory buffer to a temporary run file
    /// when adding `record` would exceed `COB_SORT_MEMORY`.
    ///
    /// # Arguments
    ///
    /// * `record` - Raw `SD` record bytes within configured [`RecordLengthBounds`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if the session is not in [`SortSessionState::AcceptingInput`]
    /// or `record.len()` violates `SD` bounds, or [`CoblangError::Io`] on spill file I/O failure.
    pub fn release(&mut self, record: &[u8]) -> Result<()> {
        if self.state != SortSessionState::AcceptingInput {
            return Err(CoblangError::SortMerge {
                message: format!("cannot RELEASE record in session state {:?}", self.state),
            });
        }
        self.config.record_bounds.validate_record(record)?;

        let byte_ceiling = self.config.memory_limit.as_bytes().min(u32::MAX as usize);
        if !self.in_memory_arena.is_empty()
            && self
                .in_memory_arena
                .payload_len()
                .saturating_add(record.len())
                > byte_ceiling
        {
            self.spill_in_memory_run()?;
        }

        self.in_memory_arena.push_record_composite(
            record,
            self.comparator.composite_fast_prefix(),
            self.comparator.alphabet(),
        );
        Ok(())
    }

    /// Starts a new pre-sorted input stream in a `MERGE` session (`USING file-i`).
    ///
    /// Flushes any previously open `MERGE` stream before starting the new stream.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if the session is not in [`SortSessionState::AcceptingMergeRuns`],
    /// or [`CoblangError::Io`] if flushing the previous run fails.
    pub fn begin_merge_run(&mut self) -> Result<()> {
        if self.state != SortSessionState::AcceptingMergeRuns {
            return Err(CoblangError::SortMerge {
                message: format!("cannot begin MERGE run in session state {:?}", self.state),
            });
        }
        self.finish_active_merge_run()?;
        self.active_merge_arena = Some(RecordArena::new());
        Ok(())
    }

    /// Appends one record from the currently active `USING` file into a `MERGE` session.
    ///
    /// # Arguments
    ///
    /// * `record` - Next record from the current pre-sorted `MERGE` input file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if not in [`SortSessionState::AcceptingMergeRuns`],
    /// [`Self::begin_merge_run`] was not called, or `record.len()` violates `SD` bounds.
    pub fn push_merge_record(&mut self, record: &[u8]) -> Result<()> {
        if self.state != SortSessionState::AcceptingMergeRuns {
            return Err(CoblangError::SortMerge {
                message: format!("cannot push MERGE record in session state {:?}", self.state),
            });
        }
        self.config.record_bounds.validate_record(record)?;
        let fast_prefix = self.comparator.primary_fast_prefix();
        let Some(arena) = &mut self.active_merge_arena else {
            return Err(CoblangError::SortMerge {
                message: String::from("push_merge_record called before begin_merge_run"),
            });
        };
        arena.push_record(record, fast_prefix);
        Ok(())
    }

    /// Convenience helper registering a complete pre-sorted `MERGE` input run (`records`).
    ///
    /// # Arguments
    ///
    /// * `records` - Ordered slice of records belonging to one `USING` input file.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] on state/length violation or [`CoblangError::Io`] on spill failure.
    pub fn add_merge_run(&mut self, records: &[Vec<u8>]) -> Result<()> {
        self.begin_merge_run()?;
        for rec in records {
            self.push_merge_record(rec)?;
        }
        self.finish_active_merge_run()
    }

    /// Completes input ingestion, sorting remaining in-memory data or opening the k-way external
    /// merge cursor, and transitions to [`SortSessionState::ReturningOutput`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if not in an input state or if spill-file headers are corrupt,
    /// or [`CoblangError::Io`] if flushing/opening spill runs fails.
    pub fn finish_input(&mut self) -> Result<()> {
        match self.state {
            SortSessionState::AcceptingInput => {
                if self.spill_files.is_empty() {
                    self.sort_in_memory_buffer();
                    self.in_memory_cursor = 0;
                } else {
                    self.spill_in_memory_run()?;
                    self.open_final_merge_cursor()?;
                }
                self.state = SortSessionState::ReturningOutput;
                Ok(())
            }
            SortSessionState::AcceptingMergeRuns => {
                self.finish_active_merge_run()?;
                if !self.spill_files.is_empty() {
                    self.open_final_merge_cursor()?;
                }
                self.state = SortSessionState::ReturningOutput;
                Ok(())
            }
            SortSessionState::ReturningOutput
            | SortSessionState::Completed
            | SortSessionState::Aborted => Err(CoblangError::SortMerge {
                message: format!("cannot finish_input in session state {:?}", self.state),
            }),
        }
    }

    /// Invokes `visitor` on a borrowed slice of the next globally sorted/merged record without allocating a `Vec<u8>` on in-memory runs.
    ///
    /// # Arguments
    ///
    /// * `visitor` - Closure inspecting or copying the next returned record slice.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if called before [`Self::finish_input`], after [`Self::abort`],
    /// or on corrupted spill frames, or [`CoblangError::Io`] on spill read failure.
    pub fn return_next_with<R>(&mut self, visitor: impl FnOnce(&[u8]) -> R) -> Result<Option<R>> {
        match self.state {
            SortSessionState::ReturningOutput => {
                if let Some(cursor) = &mut self.merge_cursor {
                    if let Some(rec) = cursor.next_record(&self.comparator)? {
                        return Ok(Some(visitor(&rec)));
                    }
                    self.cleanup_spill_artifacts();
                    self.state = SortSessionState::Completed;
                    Ok(None)
                } else if let Some(rec) = self.in_memory_arena.get_record(self.in_memory_cursor) {
                    let out = visitor(rec);
                    self.in_memory_cursor += 1;
                    Ok(Some(out))
                } else {
                    self.in_memory_arena = RecordArena::new();
                    self.state = SortSessionState::Completed;
                    Ok(None)
                }
            }
            SortSessionState::Completed => Ok(None),
            SortSessionState::AcceptingInput
            | SortSessionState::AcceptingMergeRuns
            | SortSessionState::Aborted => Err(CoblangError::SortMerge {
                message: format!("cannot RETURN record in session state {:?}", self.state),
            }),
        }
    }

    /// Returns the next globally sorted/merged record (`RETURN` verb), or `Ok(None)` at `AT END`.
    ///
    /// Automatically deletes temporary spill files and transitions to [`SortSessionState::Completed`]
    /// once the final record has been consumed.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::SortMerge`] if called before [`Self::finish_input`], after [`Self::abort`],
    /// or on corrupted spill frames, or [`CoblangError::Io`] on spill read failure.
    pub fn return_next(&mut self) -> Result<Option<Vec<u8>>> {
        self.return_next_with(<[u8]>::to_vec)
    }

    /// Drains all remaining sorted/merged records from [`SortSessionState::ReturningOutput`] into a vector.
    ///
    /// # Errors
    ///
    /// Propagates any state, framing, or I/O error from [`Self::return_next`].
    pub fn collect_remaining(&mut self) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        while let Some(rec) = self.return_next()? {
            out.push(rec);
        }
        Ok(out)
    }

    /// Sorts `self.in_memory_arena` using `key_prefix_be` fast-path and `seq_order` tie-breaking.
    pub(super) fn sort_in_memory_buffer(&mut self) {
        self.in_memory_arena.sort_entries(&self.comparator);
    }

    /// Sorts `self.in_memory_arena` and writes its ordered slices out to a new numbered spill file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `ensure_session_dir` or a downstream fallible operation fails.
    pub(super) fn spill_in_memory_run(&mut self) -> Result<()> {
        self.sort_in_memory_buffer();
        self.ensure_session_dir()?;
        let path = self.allocate_spill_path();
        write_arena_run_file(&path, &self.in_memory_arena, self.active_vfs.as_ref())?;
        self.in_memory_arena.clear();
        self.spill_files.push(path);
        self.total_spilled_runs += 1;
        Ok(())
    }

    /// Flushes `self.active_merge_arena` (if open) to a numbered spill file.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `ensure_session_dir` or a downstream fallible operation fails.
    pub(super) fn finish_active_merge_run(&mut self) -> Result<()> {
        if let Some(mut arena) = self.active_merge_arena.take() {
            arena.sort_entries_with_order(
                &self.comparator,
                crate::comparator::DuplicatesOrder::InOrder,
            );
            self.ensure_session_dir()?;
            let path = self.allocate_spill_path();
            write_arena_run_file(&path, &arena, self.active_vfs.as_ref())?;
            self.spill_files.push(path);
            self.total_spilled_runs += 1;
        }
        Ok(())
    }

    /// Lazily creates `self.session_dir` on disk (or activates [`coblang_fileio::MemoryVfs`] fallback) before the first spill file write.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::Io` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    pub(super) fn ensure_session_dir(&mut self) -> Result<()> {
        if self.active_vfs.is_some() {
            self.dir_created = true;
            return Ok(());
        }
        if !self.dir_created {
            match fs::create_dir_all(&self.session_dir) {
                Ok(()) => {
                    self.dir_created = true;
                }
                Err(err) => {
                    if let SpillStoragePolicy::OsDiskWithMemoryVfsFallback(vfs) =
                        &self.config.spill_policy
                    {
                        self.active_vfs = Some(vfs.clone());
                        self.dir_created = true;
                    } else {
                        return Err(CoblangError::Io(err));
                    }
                }
            }
        }
        Ok(())
    }

    /// Allocates the next sequential spill file path inside `self.session_dir`.
    pub(super) fn allocate_spill_path(&mut self) -> PathBuf {
        let path = self.next_spill_file_path();
        self.next_run_id += 1;
        path
    }

    /// Compacts `self.spill_files` down to `<= max_merge_fan_in` runs and opens `self.merge_cursor`.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
    pub(super) fn open_final_merge_cursor(&mut self) -> Result<()> {
        while self.spill_files.len() > self.config.max_merge_fan_in {
            let fan_in = self.config.max_merge_fan_in;
            let old_files = core::mem::take(&mut self.spill_files);
            let mut compacted = Vec::new();
            for chunk in old_files.chunks(fan_in) {
                if let [single_path] = chunk {
                    compacted.push(single_path.clone());
                } else {
                    let merged_path = self.allocate_spill_path();
                    merge_chunk_to_file(
                        chunk.to_vec(),
                        &merged_path,
                        self.config.record_bounds,
                        &self.comparator,
                        self.active_vfs.as_ref(),
                    )?;
                    compacted.push(merged_path);
                }
            }
            self.spill_files = compacted;
        }

        let final_paths = core::mem::take(&mut self.spill_files);
        let cursor = KWayMergeCursor::open(
            final_paths,
            self.config.record_bounds,
            &self.comparator,
            self.active_vfs.clone(),
        )?;
        self.merge_cursor = Some(cursor);
        Ok(())
    }

    /// Closes open readers, deletes all spill files, and removes `self.session_dir` if created.
    pub(super) fn cleanup_spill_artifacts(&mut self) {
        if let Some(mut cursor) = self.merge_cursor.take() {
            cursor.remove_backing_files();
        }
        if let Some(vfs) = &self.active_vfs {
            use coblang_fileio::VirtualFsBackend as _;
            for path in self.spill_files.drain(..) {
                let _ignored = vfs.unlink_file(&path);
            }
            self.dir_created = false;
        } else {
            for path in self.spill_files.drain(..) {
                let _ignored = fs::remove_file(path);
            }
            if self.dir_created {
                let _ignored = fs::remove_dir_all(&self.session_dir);
                self.dir_created = false;
            }
        }
    }
}

/// Returns `true` when `lhs` should emerge before `rhs` during k-way merge.
///
/// # Arguments
///
/// * `lhs` - Candidate smaller node.
/// * `rhs` - Candidate larger node.
/// * `comparator` - Active [`SortComparator`].
pub(super) fn heap_node_less(lhs: &HeapNode, rhs: &HeapNode, comparator: &SortComparator) -> bool {
    match comparator.compare_records(&lhs.record, &rhs.record) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => lhs.run_index < rhs.run_index,
    }
}

impl MergeHeap {
    /// Inserts `node` into the min-heap and restores heap order.
    ///
    /// # Arguments
    ///
    /// * `node` - [`HeapNode`] to insert.
    /// * `comparator` - Active [`SortComparator`].
    pub(super) fn push(&mut self, node: HeapNode, comparator: &SortComparator) {
        let mut idx = self.nodes.len();
        self.nodes.push(node);
        while idx > 0 {
            let parent = (idx - 1) / 2;
            let should_swap = self
                .nodes
                .get(idx)
                .zip(self.nodes.get(parent))
                .is_some_and(|(cur, par)| heap_node_less(cur, par, comparator));
            if should_swap {
                self.nodes.swap(idx, parent);
                idx = parent;
            } else {
                break;
            }
        }
    }

    /// Removes and returns the minimum [`HeapNode`], or `None` when empty.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Active [`SortComparator`].
    pub(super) fn pop_min(&mut self, comparator: &SortComparator) -> Option<HeapNode> {
        if self.nodes.is_empty() {
            return None;
        }
        let min_node = self.nodes.swap_remove(0);
        let len = self.nodes.len();
        let mut idx = 0;
        loop {
            let left = idx * 2 + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let right_smaller = right < len
                && self
                    .nodes
                    .get(right)
                    .zip(self.nodes.get(left))
                    .is_some_and(|(r_node, l_node)| heap_node_less(r_node, l_node, comparator));
            let smallest_child = if right_smaller { right } else { left };
            let child_smaller = self
                .nodes
                .get(smallest_child)
                .zip(self.nodes.get(idx))
                .is_some_and(|(c_node, p_node)| heap_node_less(c_node, p_node, comparator));
            if child_smaller {
                self.nodes.swap(idx, smallest_child);
                idx = smallest_child;
            } else {
                break;
            }
        }
        Some(min_node)
    }
}

impl Read for SpillRunReader {
    /// Reads bytes from the active OS file or in-memory VFS cursor into `buf`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte buffer receiving spill-run bytes.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Disk(r) => r.read(buf),
            Self::Memory(c) => c.read(buf),
        }
    }
}

impl KWayMergeCursor {
    /// Opens `paths`, validates headers, and primes the min-heap with each non-empty run's first record.
    ///
    /// # Arguments
    ///
    /// * `paths` - Ordered spill run file paths.
    /// * `bounds` - Validated `SD` record length bounds.
    /// * `comparator` - Active [`SortComparator`].
    /// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] backing store.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_run_record` or a downstream fallible operation fails.
    pub(super) fn open(
        paths: Vec<PathBuf>,
        bounds: RecordLengthBounds,
        comparator: &SortComparator,
        active_vfs: Option<coblang_fileio::MemoryVfs>,
    ) -> Result<Self> {
        let mut readers = Vec::with_capacity(paths.len());
        let mut heap = MergeHeap::default();

        for (run_index, path) in paths.iter().enumerate() {
            let mut reader = open_spill_run(path, active_vfs.as_ref())?;
            if let Some(first_record) = read_run_record(&mut reader, bounds)? {
                heap.push(
                    HeapNode {
                        record: first_record,
                        run_index,
                    },
                    comparator,
                );
            }
            readers.push(reader);
        }

        Ok(Self {
            readers,
            paths,
            bounds,
            heap,
            active_vfs,
        })
    }

    /// Pops the next globally smallest record and replenishes the heap from its source run.
    ///
    /// # Arguments
    ///
    /// * `comparator` - Active [`SortComparator`].
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `read_next_from_slot` or a downstream fallible operation fails.
    pub(super) fn next_record(&mut self, comparator: &SortComparator) -> Result<Option<Vec<u8>>> {
        let Some(min_node) = self.heap.pop_min(comparator) else {
            return Ok(None);
        };
        if let Some(next_rec) =
            read_next_from_slot(&mut self.readers, min_node.run_index, self.bounds)?
        {
            self.heap.push(
                HeapNode {
                    record: next_rec,
                    run_index: min_node.run_index,
                },
                comparator,
            );
        }
        Ok(Some(min_node.record))
    }

    /// Closes all open file handles and removes backing spill files from disk or VFS.
    pub(super) fn remove_backing_files(&mut self) {
        self.readers.clear();
        if let Some(vfs) = &self.active_vfs {
            use coblang_fileio::VirtualFsBackend as _;
            for path in self.paths.drain(..) {
                let _ignored = vfs.unlink_file(&path);
            }
        } else {
            for path in self.paths.drain(..) {
                let _ignored = fs::remove_file(path);
            }
        }
    }
}

/// Reads the next framed record from `readers[run_index]`.
///
/// # Arguments
///
/// * `readers` - Slice of active run readers.
/// * `run_index` - Target run slot index.
/// * `bounds` - Validated `SD` record length bounds.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn read_next_from_slot(
    readers: &mut [SpillRunReader],
    run_index: usize,
    bounds: RecordLengthBounds,
) -> Result<Option<Vec<u8>>> {
    readers
        .get_mut(run_index)
        .map_or(Ok(None), |reader| read_run_record(reader, bounds))
}

/// Writes `buf` to a transient external `SORT` spill file at `path` (or into `active_vfs` when present).
///
/// # Arguments
///
/// * `path` - Spill run file path.
/// * `buf` - Framed spill byte buffer.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError::from` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn write_spill_run_bytes(
    path: &Path,
    buf: &[u8],
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    if let Some(vfs) = active_vfs {
        use coblang_fileio::VirtualFsBackend as _;
        vfs.mount_file(path, buf);
        return Ok(());
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_TEMPORARY` (`0x0800_0100`).
        const NTFS_SPILL_FLAGS: u32 = 0x0800_0100;
        opts.custom_flags(NTFS_SPILL_FLAGS);
    }
    let mut file = opts.open(path)?;
    file.write_all(buf).map_err(CoblangError::from)
}

/// Encodes `arena`'s sorted records with `SPILL_MAGIC` header, length-prefixed frames, and `0_u32` EOF sentinel,
/// writing the buffer to `path`.
///
/// # Arguments
///
/// * `path` - Destination spill file path.
/// * `arena` - Sorted [`RecordArena`] to persist.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn write_arena_run_file(
    path: &Path,
    arena: &RecordArena,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    let total_payload = arena.payload_len().saturating_add(arena.len() * 4);
    let mut buf = Vec::with_capacity(SPILL_MAGIC.len() + total_payload + 4);
    buf.extend_from_slice(SPILL_MAGIC);
    for &entry in &arena.entries {
        append_framed_record(&mut buf, arena.record_slice(entry));
    }
    buf.extend_from_slice(&0_u32.to_le_bytes());
    write_spill_run_bytes(path, &buf, active_vfs)
}

/// Appends one `u32` little-endian length prefix + record bytes onto `buf`.
///
/// # Arguments
///
/// * `buf` - Destination byte buffer.
/// * `record` - Validated record bytes (`1..=64 MiB`).
pub(super) fn append_framed_record(buf: &mut Vec<u8>, record: &[u8]) {
    let len_u32 = u32::try_from(record.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len_u32.to_le_bytes());
    buf.extend_from_slice(record);
}

/// Merges `chunk_paths` via [`KWayMergeCursor`] into a single compacted spill file at `dest_path`,
/// removing the consumed `chunk_paths`.
///
/// # Arguments
///
/// * `chunk_paths` - Input spill run paths for this compaction batch.
/// * `dest_path` - Output compacted spill run path.
/// * `bounds` - Validated `SD` record bounds.
/// * `comparator` - Active [`SortComparator`].
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError` if `next_record` or a downstream fallible operation fails.
pub(super) fn merge_chunk_to_file(
    chunk_paths: Vec<PathBuf>,
    dest_path: &Path,
    bounds: RecordLengthBounds,
    comparator: &SortComparator,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<()> {
    let mut cursor = KWayMergeCursor::open(chunk_paths, bounds, comparator, active_vfs.cloned())?;
    let mut out_bytes = Vec::from(SPILL_MAGIC);
    while let Some(rec) = cursor.next_record(comparator)? {
        append_framed_record(&mut out_bytes, &rec);
    }
    out_bytes.extend_from_slice(&0_u32.to_le_bytes());
    cursor.remove_backing_files();
    write_spill_run_bytes(dest_path, &out_bytes, active_vfs)
}

/// Opens a spill run file (from disk or `active_vfs`) and verifies its 8-byte `SPILL_MAGIC` header.
///
/// # Arguments
///
/// * `path` - Spill run file path.
/// * `active_vfs` - Optional [`coblang_fileio::MemoryVfs`] store.
///
/// # Errors
///
/// Returns `CoblangError::Io`, `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn open_spill_run(
    path: &Path,
    active_vfs: Option<&coblang_fileio::MemoryVfs>,
) -> Result<SpillRunReader> {
    let mut reader = if let Some(vfs) = active_vfs {
        use coblang_fileio::VirtualFsBackend as _;
        let bytes = vfs.read_file(path).ok_or_else(|| {
            CoblangError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("virtual spill run not found: `{}`", path.display()),
            ))
        })?;
        SpillRunReader::Memory(std::io::Cursor::new(bytes))
    } else {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            /// `FILE_FLAG_SEQUENTIAL_SCAN` (`0x0800_0000`) for k-way sequential spill merge.
            const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
            opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
        }
        let file = opts.open(path)?;
        SpillRunReader::Disk(BufReader::new(file))
    };
    let mut magic = [0_u8; 8];
    reader.read_exact(&mut magic)?;
    if &magic != SPILL_MAGIC {
        return Err(CoblangError::SortMerge {
            message: format!("invalid spill run header magic in `{}`", path.display()),
        });
    }
    Ok(reader)
}

/// Reads one length-prefixed record frame from `reader`, returning `Ok(None)` at the `0_u32` EOF sentinel.
///
/// # Arguments
///
/// * `reader` - Open spill run stream positioned at a frame boundary.
/// * `bounds` - Validated `SD` record length bounds.
///
/// # Errors
///
/// Returns `CoblangError::SortMerge` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn read_run_record(
    reader: &mut dyn Read,
    bounds: RecordLengthBounds,
) -> Result<Option<Vec<u8>>> {
    let mut len_bytes = [0_u8; 4];
    reader.read_exact(&mut len_bytes)?;
    let raw_len = u32::from_le_bytes(len_bytes);
    if raw_len == 0 {
        return Ok(None);
    }
    let rec_len = usize::try_from(raw_len).unwrap_or(usize::MAX);
    if rec_len < bounds.min_bytes() || rec_len > bounds.max_bytes() {
        return Err(CoblangError::SortMerge {
            message: format!(
                "corrupt spill record length {rec_len} outside {}..={}",
                bounds.min_bytes(),
                bounds.max_bytes()
            ),
        });
    }
    let mut payload = vec![0_u8; rec_len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}
