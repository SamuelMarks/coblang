//! Cohesive `cursors_and_locks` submodule for `btree`.

use super::keys_and_search::{
    btree_remove, btree_upsert, read_leaf_node, resolve_leaf_value, seek_lower_bound,
    seek_upper_bound, step_leaf_next, step_leaf_prev,
};
use super::mutations::{
    apply_isam_read_lock, check_isam_mutation_lock, decode_primary_value, encode_primary_value,
    refresh_active_session_generation, release_isam_mutation_lock,
};
use super::{
    ActiveSession, AltRewritePlan, BoundInclusion, DuplicateStatusPolicy, FpiPosition,
    IsamAccessMode, IsamFile, IsamOpenMode, LeafCursorHint, LeafEntry, LeafValue, LocatedLeafEntry,
    SeqLocateOutcome, SeqReadDir, SessionState,
};
use crate::page::{DuplicateKeyPolicy, IsamSchema, KeyIndexId, Pager};
use coblang_common::{CoblangError, FileStatusKind, RecordLockSlotOffset, Result};
use coblang_fileio::{LockOutcome, ReadLockPolicy};

impl IsamFile {
    /// Executes sequential forward `READ` / `READ NEXT` along the active Key of Reference.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn read_next(&mut self) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        self.read_sequential_impl(SeqReadDir::Next, ReadLockPolicy::DefaultLock)
    }

    /// Executes sequential forward `READ NEXT` honoring per-statement `lock_policy` (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn read_next_with_lock(
        &mut self,
        lock_policy: ReadLockPolicy,
    ) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        self.read_sequential_impl(SeqReadDir::Next, lock_policy)
    }

    /// Executes sequential backward `READ PREVIOUS` along the active Key of Reference.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn read_previous(&mut self) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        self.read_sequential_impl(SeqReadDir::Previous, ReadLockPolicy::DefaultLock)
    }

    /// Executes sequential backward `READ PREVIOUS` honoring per-statement `lock_policy` (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn read_previous_with_lock(
        &mut self,
        lock_policy: ReadLockPolicy,
    ) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        self.read_sequential_impl(SeqReadDir::Previous, lock_policy)
    }

    /// Internal shared sequential `READ NEXT` / `READ PREVIOUS` implementation.
    ///
    /// # Arguments
    ///
    /// * `dir` - Forward (`Next`) vs backward (`Previous`) traversal direction.
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    ///
    /// # Errors
    ///
    /// Returns `Err(Option<Vec<u8>>))` when validation, decoding, or execution fails.
    pub(super) fn read_sequential_impl(
        &mut self,
        dir: SeqReadDir,
        lock_policy: ReadLockPolicy,
    ) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        if self.access_mode == IsamAccessMode::Random {
            return Ok((FileStatusKind::ReadWrongOpenMode47, None));
        }
        let sess = match self.session.as_mut() {
            None => return Ok((FileStatusKind::ReadWrongOpenMode47, None)),
            Some(SessionState::OptionalMissingInput { exhausted }) => {
                if *exhausted {
                    return Ok((FileStatusKind::ReadBeyondEnd46, None));
                }
                *exhausted = true;
                return Ok((FileStatusKind::AtEnd10, None));
            }
            Some(SessionState::Active(active)) => active.as_mut(),
        };
        if !matches!(sess.mode, IsamOpenMode::Input | IsamOpenMode::Io) {
            return Ok((FileStatusKind::ReadWrongOpenMode47, None));
        }
        refresh_active_session_generation(sess)?;
        sess.last_read_primary_key = None;

        let key_id = sess.key_of_ref;
        let cur_epoch = sess
            .epochs
            .get(usize::from(key_id.as_u16()))
            .copied()
            .unwrap_or(0);

        let loc = match locate_sequential_target(sess, key_id, cur_epoch, dir)? {
            SeqLocateOutcome::Exhausted46 => {
                return Ok((FileStatusKind::ReadBeyondEnd46, None));
            }
            SeqLocateOutcome::AtEnd10 => {
                sess.fpi = FpiPosition::ExhaustedOrInvalid;
                return Ok((FileStatusKind::AtEnd10, None));
            }
            SeqLocateOutcome::Found(entry) => entry,
        };

        let (primary_sort_key, record_bytes) =
            resolve_located_record(&mut sess.pager, &self.schema, key_id, &loc.entry)?;
        if let Some(binding) = self.lock_binding.as_mut() {
            let pk_raw = self
                .schema
                .primary_key()
                .extract_within_validated_record(&record_bytes);
            let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
            if let LockOutcome::Denied(kind) =
                apply_isam_read_lock(binding, sess.mode == IsamOpenMode::Io, lock_policy, slot)
            {
                return Ok((kind, None));
            }
        }
        let primary_spec = self.schema.primary_key();
        let key_spec = self.schema.key_spec(key_id).unwrap_or(primary_spec);
        let has_more_dups = if key_spec.duplicates() == DuplicateKeyPolicy::AllowedFifo {
            let neighbor = match dir {
                SeqReadDir::Next => step_leaf_next(&mut sess.pager, loc.leaf_id, loc.slot)?,
                SeqReadDir::Previous => step_leaf_prev(&mut sess.pager, loc.leaf_id, loc.slot)?,
            };
            neighbor.is_some_and(|n| n.entry.key == loc.entry.key)
        } else {
            false
        };

        sess.fpi = FpiPosition::PositionedAfterRead {
            key: loc.entry.key,
            seq: loc.entry.seq,
            hint: LeafCursorHint {
                epoch: cur_epoch,
                leaf_id: loc.leaf_id,
                slot: loc.slot,
            },
        };
        sess.last_read_primary_key = Some(primary_sort_key);

        Ok((
            if has_more_dups {
                FileStatusKind::SuccessDuplicateKey02
            } else {
                FileStatusKind::Success00
            },
            Some(record_bytes),
        ))
    }

    /// Executes keyed random/dynamic `READ file [KEY IS key_id]` by exact full key.
    ///
    /// # Arguments
    ///
    /// * `key_id` - Primary or alternate key index selector.
    /// * `raw_key` - Exact full-width raw key bytes (`raw_key.len() == key_spec.total_byte_len()`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `key_id` or `raw_key.len()` is invalid, or
    /// [`CoblangError`] on underlying storage failure.
    pub fn read_by_key(
        &mut self,
        key_id: KeyIndexId,
        raw_key: &[u8],
    ) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        self.read_by_key_with_lock(key_id, raw_key, ReadLockPolicy::DefaultLock)
    }

    /// Executes keyed random/dynamic `READ file [KEY IS key_id]` honoring per-statement `lock_policy` (`"51"`).
    ///
    /// # Arguments
    ///
    /// * `key_id` - Primary or alternate key index selector.
    /// * `raw_key` - Exact full-width raw key bytes (`raw_key.len() == key_spec.total_byte_len()`).
    /// * `lock_policy` - Per-statement [`ReadLockPolicy`].
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `key_id` or `raw_key.len()` is invalid, or
    /// [`CoblangError`] on underlying storage failure.
    pub fn read_by_key_with_lock(
        &mut self,
        key_id: KeyIndexId,
        raw_key: &[u8],
        lock_policy: ReadLockPolicy,
    ) -> Result<(FileStatusKind, Option<Vec<u8>>)> {
        let key_id = self.remap_declared_key_id(key_id)?;
        let key_spec = self.schema.key_spec(key_id)?;
        if raw_key.len() != key_spec.total_byte_len() {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "ReadKeyBytes",
                value: format!("len={}", raw_key.len()),
                reason: format!(
                    "keyed READ requires exact key length {}",
                    key_spec.total_byte_len()
                ),
            });
        }
        let sort_key = self.schema.encode_key_for_spec(key_spec, raw_key);

        if self.access_mode == IsamAccessMode::Sequential {
            return Ok((FileStatusKind::ReadWrongOpenMode47, None));
        }
        let sess = match self.session.as_mut() {
            None => return Ok((FileStatusKind::ReadWrongOpenMode47, None)),
            Some(SessionState::OptionalMissingInput { exhausted }) => {
                *exhausted = true;
                return Ok((FileStatusKind::RecordNotFound23, None));
            }
            Some(SessionState::Active(active)) => active.as_mut(),
        };
        if !matches!(sess.mode, IsamOpenMode::Input | IsamOpenMode::Io) {
            return Ok((FileStatusKind::ReadWrongOpenMode47, None));
        }
        refresh_active_session_generation(sess)?;
        sess.last_read_primary_key = None;
        sess.key_of_ref = key_id;
        if key_spec.is_suppressed(raw_key) {
            sess.fpi = FpiPosition::ExhaustedOrInvalid;
            return Ok((FileStatusKind::RecordNotFound23, None));
        }

        let found = seek_lower_bound(
            &mut sess.pager,
            key_id,
            &sort_key,
            0,
            BoundInclusion::Inclusive,
        )?
        .filter(|loc| loc.entry.key == sort_key);

        let Some(loc) = found else {
            sess.fpi = FpiPosition::ExhaustedOrInvalid;
            return Ok((FileStatusKind::RecordNotFound23, None));
        };

        let (primary_sort_key, record_bytes) =
            resolve_located_record(&mut sess.pager, &self.schema, key_id, &loc.entry)?;
        if let Some(binding) = self.lock_binding.as_mut() {
            let pk_raw = self
                .schema
                .primary_key()
                .extract_within_validated_record(&record_bytes);
            let slot = RecordLockSlotOffset::from_key_bytes(&pk_raw);
            if let LockOutcome::Denied(kind) =
                apply_isam_read_lock(binding, sess.mode == IsamOpenMode::Io, lock_policy, slot)
            {
                return Ok((kind, None));
            }
        }
        let has_more_dups = self.duplicate_status_policy == DuplicateStatusPolicy::Iso85
            && key_spec.duplicates() == DuplicateKeyPolicy::AllowedFifo
            && step_leaf_next(&mut sess.pager, loc.leaf_id, loc.slot)?
                .is_some_and(|n| n.entry.key == loc.entry.key);

        let cur_epoch = sess
            .epochs
            .get(usize::from(key_id.as_u16()))
            .copied()
            .unwrap_or(0);
        sess.fpi = FpiPosition::PositionedAfterRead {
            key: loc.entry.key,
            seq: loc.entry.seq,
            hint: LeafCursorHint {
                epoch: cur_epoch,
                leaf_id: loc.leaf_id,
                slot: loc.slot,
            },
        };
        sess.last_read_primary_key = Some(primary_sort_key);

        Ok((
            if has_more_dups {
                FileStatusKind::SuccessDuplicateKey02
            } else {
                FileStatusKind::Success00
            },
            Some(record_bytes),
        ))
    }

    /// Executes COBOL `WRITE` inserting `record` across the primary and all alternate B+Trees atomically.
    ///
    /// # Arguments
    ///
    /// * `record` - Logical record bytes (`min_bytes..=max_bytes`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn write(&mut self, record: &[u8]) -> Result<FileStatusKind> {
        let Some(SessionState::Active(sess)) = self.session.as_mut() else {
            return Ok(FileStatusKind::WriteWrongOpenMode48);
        };
        let sess = sess.as_mut();
        let valid_mode = match self.access_mode {
            IsamAccessMode::Sequential => {
                matches!(sess.mode, IsamOpenMode::Output | IsamOpenMode::Extend)
            }
            IsamAccessMode::Random | IsamAccessMode::Dynamic => {
                matches!(sess.mode, IsamOpenMode::Output | IsamOpenMode::Io)
            }
        };
        if !valid_mode {
            return Ok(FileStatusKind::WriteWrongOpenMode48);
        }
        if !self.schema.record_bounds().contains_len(record.len()) {
            return Ok(FileStatusKind::RewriteLengthMismatch44);
        }
        refresh_active_session_generation(sess)?;

        let primary_raw = self
            .schema
            .primary_key()
            .extract_within_validated_record(record);
        let primary_sort_key = self
            .schema
            .encode_key_for_spec(self.schema.primary_key(), &primary_raw);

        if self.access_mode == IsamAccessMode::Sequential
            && let Some(prev) = &sess.last_seq_written_primary_key
            && primary_sort_key <= *prev
        {
            return Ok(FileStatusKind::InvalidKeySequence21);
        }

        if seek_lower_bound(
            &mut sess.pager,
            KeyIndexId::PRIMARY,
            &primary_sort_key,
            0,
            BoundInclusion::Inclusive,
        )?
        .is_some_and(|loc| loc.entry.key == primary_sort_key)
        {
            return Ok(FileStatusKind::DuplicateKey22);
        }

        let alt_count = self.schema.alternate_keys().len();
        let mut encoded_alt_keys = Vec::with_capacity(alt_count);
        let mut had_allowed_duplicate = false;

        for (ord, alt_spec) in self.schema.alternate_keys().iter().enumerate() {
            let alt_id = KeyIndexId::from_validated_ordinal(u16::try_from(ord).unwrap_or(0));
            let raw_alt = alt_spec.extract_within_validated_record(record);
            if alt_spec.is_suppressed(&raw_alt) {
                encoded_alt_keys.push((alt_id, alt_spec.duplicates(), None));
                continue;
            }
            let sort_alt = self.schema.encode_key_for_spec(alt_spec, &raw_alt);
            if seek_lower_bound(
                &mut sess.pager,
                alt_id,
                &sort_alt,
                0,
                BoundInclusion::Inclusive,
            )?
            .is_some_and(|loc| loc.entry.key == sort_alt)
            {
                match alt_spec.duplicates() {
                    DuplicateKeyPolicy::Unique => return Ok(FileStatusKind::DuplicateKey22),
                    DuplicateKeyPolicy::AllowedFifo => had_allowed_duplicate = true,
                }
            }
            encoded_alt_keys.push((alt_id, alt_spec.duplicates(), Some(sort_alt)));
        }

        commit_write_trees(sess, &primary_sort_key, &encoded_alt_keys, record)?;
        if self.access_mode == IsamAccessMode::Sequential {
            sess.last_seq_written_primary_key = Some(primary_sort_key);
        }
        Ok(if had_allowed_duplicate {
            FileStatusKind::SuccessDuplicateKey02
        } else {
            FileStatusKind::Success00
        })
    }

    /// Executes COBOL `REWRITE` updating primary payload and all changed alternate B+Trees atomically.
    ///
    /// # Arguments
    ///
    /// * `record` - Replacement record bytes (`min_bytes..=max_bytes`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn rewrite(&mut self, record: &[u8]) -> Result<FileStatusKind> {
        let Some(SessionState::Active(sess)) = self.session.as_mut() else {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        };
        let sess = sess.as_mut();
        if sess.mode != IsamOpenMode::Io {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        }
        refresh_active_session_generation(sess)?;
        let prior_read_pk = sess.last_read_primary_key.take();
        if self.access_mode == IsamAccessMode::Sequential && prior_read_pk.is_none() {
            return Ok(FileStatusKind::NoPriorRead43);
        }
        if !self.schema.record_bounds().contains_len(record.len()) {
            return Ok(FileStatusKind::RewriteLengthMismatch44);
        }

        let primary_raw = self
            .schema
            .primary_key()
            .extract_within_validated_record(record);
        let primary_slot = RecordLockSlotOffset::from_key_bytes(&primary_raw);
        if let Some(denied) = check_isam_mutation_lock(self.lock_binding.as_ref(), primary_slot) {
            return Ok(denied);
        }
        let primary_sort_key = self
            .schema
            .encode_key_for_spec(self.schema.primary_key(), &primary_raw);

        if self.access_mode == IsamAccessMode::Sequential
            && prior_read_pk.as_ref() != Some(&primary_sort_key)
        {
            return Ok(FileStatusKind::InvalidKeySequence21);
        }

        let Some(old_loc) = seek_lower_bound(
            &mut sess.pager,
            KeyIndexId::PRIMARY,
            &primary_sort_key,
            0,
            BoundInclusion::Inclusive,
        )?
        .filter(|loc| loc.entry.key == primary_sort_key) else {
            return Ok(FileStatusKind::RecordNotFound23);
        };

        let old_primary_raw = resolve_leaf_value(&mut sess.pager, &old_loc.entry.value)?;
        let alt_count = self.schema.alternate_keys().len();
        let path_label = String::from(sess.pager.path_label());
        let (old_alt_seqs, old_record) =
            decode_primary_value(&old_primary_raw, alt_count, &path_label)?;

        let (plans, had_allowed_duplicate) = match prepare_rewrite_plans(
            &mut sess.pager,
            &self.schema,
            &old_record,
            &old_alt_seqs,
            record,
            self.duplicate_status_policy,
        )? {
            Ok(pair) => pair,
            Err(dup_status) => return Ok(dup_status),
        };

        commit_rewrite_trees(sess, &primary_sort_key, &plans, record, &path_label)?;
        release_isam_mutation_lock(self.lock_binding.as_mut(), primary_slot, false);
        Ok(if had_allowed_duplicate {
            FileStatusKind::SuccessDuplicateKey02
        } else {
            FileStatusKind::Success00
        })
    }

    /// Executes COBOL `DELETE` in `ACCESS MODE IS SEQUENTIAL` (deleting the last-read record).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on underlying storage I/O or page-checksum corruption.
    pub fn delete_sequential(&mut self) -> Result<FileStatusKind> {
        let Some(SessionState::Active(sess)) = self.session.as_mut() else {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        };
        if sess.mode != IsamOpenMode::Io || self.access_mode != IsamAccessMode::Sequential {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        }
        refresh_active_session_generation(sess)?;
        let Some(target_pk) = sess.last_read_primary_key.take() else {
            return Ok(FileStatusKind::NoPriorRead43);
        };
        if let Some(binding) = self.lock_binding.as_mut()
            && let Some(prev) = binding.auto_locked_slot.take()
        {
            binding
                .locks
                .release_single_lock_slot(&binding.path, binding.connector, prev);
        }
        delete_by_encoded_primary_key(sess.as_mut(), &self.schema, &target_pk)
    }

    /// Executes COBOL `DELETE` in `RANDOM` or `DYNAMIC` mode by primary key.
    ///
    /// # Arguments
    ///
    /// * `raw_primary_key` - Exact full-width raw primary key bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw_primary_key.len()` mismatches the
    /// primary key length, or [`CoblangError`] on storage failure.
    pub fn delete_by_primary_key(&mut self, raw_primary_key: &[u8]) -> Result<FileStatusKind> {
        let pk_len = self.schema.primary_key().total_byte_len();
        if raw_primary_key.len() != pk_len {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "DeletePrimaryKey",
                value: format!("len={}", raw_primary_key.len()),
                reason: format!("DELETE requires exact primary key length {pk_len}"),
            });
        }
        let target_pk = self
            .schema
            .encode_key_for_spec(self.schema.primary_key(), raw_primary_key);

        let Some(SessionState::Active(sess)) = self.session.as_mut() else {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        };
        if sess.mode != IsamOpenMode::Io || self.access_mode == IsamAccessMode::Sequential {
            return Ok(FileStatusKind::RewriteDeleteWrongOpenMode49);
        }
        refresh_active_session_generation(sess)?;
        let primary_slot = RecordLockSlotOffset::from_key_bytes(raw_primary_key);
        if let Some(denied) = check_isam_mutation_lock(self.lock_binding.as_ref(), primary_slot) {
            return Ok(denied);
        }
        sess.last_read_primary_key = None;
        let status = delete_by_encoded_primary_key(sess.as_mut(), &self.schema, &target_pk)?;
        if status.code().is_success() {
            release_isam_mutation_lock(self.lock_binding.as_mut(), primary_slot, true);
        }
        Ok(status)
    }
}

/// Resolves the next or previous [`LocatedLeafEntry`] from `sess.fpi` (using $O(1)$ hints when valid).
///
/// # Arguments
///
/// * `sess` - Active open session.
/// * `key_id` - Active Key of Reference.
/// * `cur_epoch` - Current mutation epoch of `key_id`.
/// * `dir` - Forward (`Next`) vs backward (`Previous`) read direction.
///
/// # Errors
///
/// Returns `CoblangError` if `seek_lower_bound`, `read_leaf_node` or a downstream fallible operation fails.
pub(super) fn locate_sequential_target(
    sess: &mut ActiveSession,
    key_id: KeyIndexId,
    cur_epoch: u64,
    dir: SeqReadDir,
) -> Result<SeqLocateOutcome> {
    let opt = match sess.fpi.clone() {
        FpiPosition::ExhaustedOrInvalid => return Ok(SeqLocateOutcome::Exhausted46),
        FpiPosition::BeforeFirst => match dir {
            SeqReadDir::Next => {
                seek_lower_bound(&mut sess.pager, key_id, &[], 0, BoundInclusion::Inclusive)?
            }
            SeqReadDir::Previous => None,
        },
        FpiPosition::PositionedAt { key, seq, hint } => {
            if hint.epoch == cur_epoch {
                let leaf = read_leaf_node(&mut sess.pager, hint.leaf_id)?;
                let entry = leaf
                    .entries
                    .get(hint.slot.as_usize())
                    .cloned()
                    .unwrap_or(LeafEntry {
                        key: Vec::new(),
                        seq: 0,
                        value: LeafValue::Inline(Vec::new()),
                    });
                Some(LocatedLeafEntry {
                    leaf_id: hint.leaf_id,
                    slot: hint.slot,
                    entry,
                })
            } else {
                let inc = BoundInclusion::Inclusive;
                match dir {
                    SeqReadDir::Next => seek_lower_bound(&mut sess.pager, key_id, &key, seq, inc)?,
                    SeqReadDir::Previous => {
                        seek_upper_bound(&mut sess.pager, key_id, &key, seq, inc)?
                    }
                }
            }
        }
        FpiPosition::PositionedAfterRead { key, seq, hint } => {
            if hint.epoch == cur_epoch {
                match dir {
                    SeqReadDir::Next => step_leaf_next(&mut sess.pager, hint.leaf_id, hint.slot)?,
                    SeqReadDir::Previous => {
                        step_leaf_prev(&mut sess.pager, hint.leaf_id, hint.slot)?
                    }
                }
            } else {
                let exc = BoundInclusion::Exclusive;
                match dir {
                    SeqReadDir::Next => seek_lower_bound(&mut sess.pager, key_id, &key, seq, exc)?,
                    SeqReadDir::Previous => {
                        seek_upper_bound(&mut sess.pager, key_id, &key, seq, exc)?
                    }
                }
            }
        }
    };
    Ok(opt.map_or(SeqLocateOutcome::AtEnd10, SeqLocateOutcome::Found))
}

/// Atomically inserts a new record into all alternate B+Trees and the primary B+Tree.
///
/// # Arguments
///
/// * `sess` - Active writable session.
/// * `primary_sort_key` - Collation-encoded primary key bytes.
/// * `encoded_alt_keys` - Pre-validated `(alt_id, policy, sort_alt)` tuples.
/// * `record` - Logical record bytes.
///
/// # Errors
///
/// Returns `CoblangError` if `alloc_dup_seq` or a downstream fallible operation fails.
pub(super) fn commit_write_trees(
    sess: &mut ActiveSession,
    primary_sort_key: &[u8],
    encoded_alt_keys: &[(KeyIndexId, DuplicateKeyPolicy, Option<Vec<u8>>)],
    record: &[u8],
) -> Result<()> {
    let saved_epochs = sess.epochs;
    sess.pager.begin_tx();
    let tx_res = (|| -> Result<()> {
        let path_label = String::from(sess.pager.path_label());
        let fifo_seq = sess.pager.header_mut().alloc_dup_seq(&path_label)?;
        let mut alt_seqs = Vec::with_capacity(encoded_alt_keys.len());
        for &(alt_id, policy, ref sort_alt_opt) in encoded_alt_keys {
            let Some(sort_alt) = sort_alt_opt else {
                alt_seqs.push(u64::MAX);
                continue;
            };
            let seq = match policy {
                DuplicateKeyPolicy::Unique => 0,
                DuplicateKeyPolicy::AllowedFifo => fifo_seq,
            };
            alt_seqs.push(seq);
            let ep_idx = usize::from(alt_id.as_u16());
            let mut alt_ep = sess.epochs.get(ep_idx).copied().unwrap_or(0);
            btree_upsert(
                &mut sess.pager,
                alt_id,
                sort_alt.clone(),
                seq,
                primary_sort_key.to_vec(),
                &mut alt_ep,
            )?;
            let _ignored = sess.epochs.get_mut(ep_idx).map(|slot| *slot = alt_ep);
        }
        let primary_val = encode_primary_value(&alt_seqs, record);
        let mut pri_ep = sess.epochs[0];
        btree_upsert(
            &mut sess.pager,
            KeyIndexId::PRIMARY,
            primary_sort_key.to_vec(),
            0,
            primary_val,
            &mut pri_ep,
        )?;
        sess.epochs[0] = pri_ep;
        sess.pager.header_mut().record_count = sess.pager.header().record_count.saturating_add(1);
        Ok(())
    })();

    if let Err(err) = tx_res {
        sess.pager.rollback_tx();
        sess.epochs = saved_epochs;
        return Err(err);
    }
    if let Err(err) = sess.pager.commit_tx() {
        sess.epochs = saved_epochs;
        return Err(err);
    }
    Ok(())
}

/// Counts up to `2` entries matching `sort_key` inside `alt_id` (`0`, `1`, or `2`).
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `alt_id` - Target alternate key selector.
/// * `sort_key` - Collation-encoded alternate key bytes.
///
/// # Errors
///
/// Returns `CoblangError` if `seek_lower_bound`, `step_leaf_next` or a downstream fallible operation fails.
pub(super) fn count_key_up_to_two(
    pager: &mut Pager,
    alt_id: KeyIndexId,
    sort_key: &[u8],
) -> Result<u8> {
    let Some(first) = seek_lower_bound(pager, alt_id, sort_key, 0, BoundInclusion::Inclusive)?
    else {
        return Ok(0);
    };
    if first.entry.key != sort_key {
        return Ok(0);
    }
    let has_second = step_leaf_next(pager, first.leaf_id, first.slot)?
        .is_some_and(|second| second.entry.key == sort_key);
    Ok(if has_second { 2 } else { 1 })
}

/// Validates all alternate keys for `REWRITE` prior to mutating any B+Tree.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `schema` - File [`IsamSchema`].
/// * `old_record` - Existing record bytes.
/// * `old_alt_seqs` - Existing per-alternate-key FIFO sequence numbers.
/// * `new_record` - Replacement record bytes.
/// * `dup_policy` - Dialect duplicate-key `"02"` reporting policy.
///
/// # Errors
///
/// Returns `CoblangError` if `count_key_up_to_two` or a downstream fallible operation fails.
pub(super) fn prepare_rewrite_plans(
    pager: &mut Pager,
    schema: &IsamSchema,
    old_record: &[u8],
    old_alt_seqs: &[u64],
    new_record: &[u8],
    dup_policy: DuplicateStatusPolicy,
) -> Result<core::result::Result<(Vec<AltRewritePlan>, bool), FileStatusKind>> {
    let mut plans = Vec::with_capacity(schema.alternate_keys().len());
    let mut had_allowed_duplicate = false;

    for (ord, alt_spec) in schema.alternate_keys().iter().enumerate() {
        let alt_id = KeyIndexId::from_validated_ordinal(u16::try_from(ord).unwrap_or(0));
        let old_raw = alt_spec.extract_within_validated_record(old_record);
        let old_seq = old_alt_seqs.get(ord).copied().unwrap_or(0);
        let old_suppressed = old_seq == u64::MAX;
        let old_sort_key = schema.encode_key_for_spec(alt_spec, &old_raw);

        let new_raw = alt_spec.extract_within_validated_record(new_record);
        let new_suppressed = alt_spec.is_suppressed(&new_raw);
        let new_sort_key = schema.encode_key_for_spec(alt_spec, &new_raw);

        let (remove_old, insert_new) = match (old_suppressed, new_suppressed) {
            (true, true) => (false, false),
            (false, true) => (true, false),
            (true, false) => (false, true),
            (false, false) => {
                let changed = new_sort_key != old_sort_key;
                (changed, changed)
            }
        };

        if !new_suppressed {
            let existing_count = count_key_up_to_two(pager, alt_id, &new_sort_key)?;
            if insert_new {
                if existing_count >= 1 {
                    match alt_spec.duplicates() {
                        DuplicateKeyPolicy::Unique => {
                            return Ok(Err(FileStatusKind::DuplicateKey22));
                        }
                        DuplicateKeyPolicy::AllowedFifo => had_allowed_duplicate = true,
                    }
                }
            } else if dup_policy == DuplicateStatusPolicy::Iso85
                && alt_spec.duplicates() == DuplicateKeyPolicy::AllowedFifo
                && existing_count >= 2
            {
                had_allowed_duplicate = true;
            }
        }

        plans.push(AltRewritePlan {
            alt_id,
            policy: alt_spec.duplicates(),
            old_sort_key,
            old_seq,
            new_sort_key,
            remove_old,
            insert_new,
        });
    }
    Ok(Ok((plans, had_allowed_duplicate)))
}

/// Atomically applies validated `REWRITE` updates across changed alternate B+Trees and the primary B+Tree.
///
/// # Arguments
///
/// * `sess` - Active `I-O` session.
/// * `primary_sort_key` - Unchanged collation-encoded primary key.
/// * `plans` - Validated per-alternate-key mutation plans.
/// * `record` - Replacement record bytes.
/// * `path_label` - Diagnostic file path label.
///
/// # Errors
///
/// Returns `CoblangError` if `btree_remove`, `alloc_dup_seq` or a downstream fallible operation fails.
pub(super) fn commit_rewrite_trees(
    sess: &mut ActiveSession,
    primary_sort_key: &[u8],
    plans: &[AltRewritePlan],
    record: &[u8],
    path_label: &str,
) -> Result<()> {
    let saved_epochs = sess.epochs;
    sess.pager.begin_tx();
    let tx_res = (|| -> Result<()> {
        let mut new_alt_seqs = Vec::with_capacity(plans.len());
        for plan in plans {
            if !plan.remove_old && !plan.insert_new {
                new_alt_seqs.push(plan.old_seq);
                continue;
            }
            let ep_idx = usize::from(plan.alt_id.as_u16());
            let mut alt_ep = sess.epochs.get(ep_idx).copied().unwrap_or(0);
            if plan.remove_old {
                btree_remove(
                    &mut sess.pager,
                    plan.alt_id,
                    &plan.old_sort_key,
                    plan.old_seq,
                    &mut alt_ep,
                )?;
            }
            let new_seq = if plan.insert_new {
                let s = match plan.policy {
                    DuplicateKeyPolicy::Unique => 0,
                    DuplicateKeyPolicy::AllowedFifo => {
                        sess.pager.header_mut().alloc_dup_seq(path_label)?
                    }
                };
                btree_upsert(
                    &mut sess.pager,
                    plan.alt_id,
                    plan.new_sort_key.clone(),
                    s,
                    primary_sort_key.to_vec(),
                    &mut alt_ep,
                )?;
                s
            } else {
                u64::MAX
            };
            let _ignored = sess.epochs.get_mut(ep_idx).map(|slot| *slot = alt_ep);
            new_alt_seqs.push(new_seq);
        }

        let primary_val = encode_primary_value(&new_alt_seqs, record);
        let mut pri_ep = sess.epochs[0];
        btree_upsert(
            &mut sess.pager,
            KeyIndexId::PRIMARY,
            primary_sort_key.to_vec(),
            0,
            primary_val,
            &mut pri_ep,
        )?;
        sess.epochs[0] = pri_ep;
        Ok(())
    })();

    if let Err(err) = tx_res {
        sess.pager.rollback_tx();
        sess.epochs = saved_epochs;
        return Err(err);
    }
    if let Err(err) = sess.pager.commit_tx() {
        sess.epochs = saved_epochs;
        return Err(err);
    }
    Ok(())
}

/// Resolves a located [`LeafEntry`] to `(primary_sort_key, record_bytes)`.
///
/// # Arguments
///
/// * `pager` - Active [`Pager`].
/// * `_schema` - Active [`IsamSchema`] witness.
/// * `key_id` - Index from which `entry` was read.
/// * `entry` - Located [`LeafEntry`].
///
/// # Errors
///
/// Returns `CoblangError::IsamStorage` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
pub(super) fn resolve_located_record(
    pager: &mut Pager,
    _schema: &IsamSchema,
    key_id: KeyIndexId,
    entry: &LeafEntry,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let path_label = String::from(pager.path_label());
    let alt_count = pager.header().schema.alternate_keys().len();
    if key_id.is_primary() {
        let raw_val = resolve_leaf_value(pager, &entry.value)?;
        let (_, record) = decode_primary_value(&raw_val, alt_count, &path_label)?;
        return Ok((entry.key.clone(), record));
    }
    let primary_sort_key = resolve_leaf_value(pager, &entry.value)?;
    let pri_loc = seek_lower_bound(
        pager,
        KeyIndexId::PRIMARY,
        &primary_sort_key,
        0,
        BoundInclusion::Inclusive,
    )?
    .filter(|loc| loc.entry.key == primary_sort_key)
    .ok_or_else(|| CoblangError::IsamStorage {
        path: std::path::PathBuf::from(path_label.clone()),
        page_id: 0,
        message: String::from("dangling alternate key pointer: primary record missing"),
    })?;
    let raw_val = resolve_leaf_value(pager, &pri_loc.entry.value)?;
    let (_, record) = decode_primary_value(&raw_val, alt_count, &path_label)?;
    Ok((primary_sort_key, record))
}

/// Removes `primary_sort_key` from the Primary B+Tree and all Alternate B+Trees atomically.
///
/// # Arguments
///
/// * `sess` - Active `I-O` [`ActiveSession`].
/// * `schema` - File [`IsamSchema`].
/// * `primary_sort_key` - Collation-encoded primary key bytes.
///
/// # Errors
///
/// Returns `CoblangError` if `seek_lower_bound`, `btree_remove` or a downstream fallible operation fails.
pub(super) fn delete_by_encoded_primary_key(
    sess: &mut ActiveSession,
    schema: &IsamSchema,
    primary_sort_key: &[u8],
) -> Result<FileStatusKind> {
    let exists = seek_lower_bound(
        &mut sess.pager,
        KeyIndexId::PRIMARY,
        primary_sort_key,
        0,
        BoundInclusion::Inclusive,
    )?
    .is_some_and(|loc| loc.entry.key == primary_sort_key);
    if !exists {
        return Ok(FileStatusKind::RecordNotFound23);
    }

    let saved_epochs = sess.epochs;
    sess.pager.begin_tx();
    let tx_res = (|| -> Result<()> {
        let mut pri_ep = sess.epochs[0];
        let removed_raw = btree_remove(
            &mut sess.pager,
            KeyIndexId::PRIMARY,
            primary_sort_key,
            0,
            &mut pri_ep,
        )?
        .unwrap_or_default();
        sess.epochs[0] = pri_ep;
        let path_label = String::from(sess.pager.path_label());
        let alt_count = schema.alternate_keys().len();
        let (alt_seqs, old_record) = decode_primary_value(&removed_raw, alt_count, &path_label)?;

        for (ord, alt_spec) in schema.alternate_keys().iter().enumerate() {
            let seq = alt_seqs.get(ord).copied().unwrap_or(0);
            if seq == u64::MAX {
                continue;
            }
            let raw_alt = alt_spec.extract_within_validated_record(&old_record);
            let alt_id = KeyIndexId::from_validated_ordinal(u16::try_from(ord).unwrap_or(0));
            let sort_alt = schema.encode_key_for_spec(alt_spec, &raw_alt);
            let ep_idx = usize::from(alt_id.as_u16());
            let mut alt_ep = sess.epochs.get(ep_idx).copied().unwrap_or(0);
            btree_remove(&mut sess.pager, alt_id, &sort_alt, seq, &mut alt_ep)?;
            let _ignored = sess.epochs.get_mut(ep_idx).map(|slot| *slot = alt_ep);
        }
        sess.pager.header_mut().record_count = sess.pager.header().record_count.saturating_sub(1);
        Ok(())
    })();

    if let Err(err) = tx_res {
        sess.pager.rollback_tx();
        sess.epochs = saved_epochs;
        return Err(err);
    }
    if let Err(err) = sess.pager.commit_tx() {
        sess.epochs = saved_epochs;
        return Err(err);
    }
    Ok(FileStatusKind::Success00)
}
