//! Cohesive `sort_file_abi_part2` submodule for `fileio_abi`.

use super::assign_resolver::ensure_connector_registered;

use super::extfh_bridge::maybe_trace_write;

use super::fh_registers_abi::{
    copy_record_into_fd, execute_write_on_connector, finalize_post_io, is_status_success,
    store_status_if_present,
};

use super::open_close_abi::{dispatch_callfh_write, ensure_connector_fh_reg};

use super::state_and_connectors::{active_callfh_handler, mark_tx_connector_dirty};

use super::{
    BulkGivingDrainSpec, ConnectorWriteOutputs, ConnectorWriteParams, FileIoThreadState,
    PostIoDispatchSpec,
};

use coblang_rt_core::fileio_wire::POST_IO_FATAL_ABORT;

/// Writes one returned `SORT`/`MERGE` record `rec` into the open `GIVING` connector `spec_bytes`.
///
/// # Arguments
///
/// * `st` - Mutable thread-local [`FileIoThreadState`].
/// * `spec_bytes` - Validated `FileConnectorWireSpec` bytes for the open `GIVING` connector.
/// * `drain` - [`BulkGivingDrainSpec`] buffer pointers and bounds.
/// * `rec` - Returned record slice from `SortSession`.
///
/// # Safety
///
/// Non-null `sd_ptr`, `fd_ptr`, and `status_ptr` in `drain` must be writable for `sd_max_len`, `fd_max_len`, and `2` bytes respectively.
#[expect(
    unsafe_code,
    reason = "Copies returned record into disjointly scoped `sd_ptr`/`fd_ptr` buffers and updates `status_ptr`."
)]
pub(super) unsafe fn drain_single_record_into_connector(
    st: &mut FileIoThreadState,
    spec_bytes: &[u8],
    drain: &BulkGivingDrainSpec,
    rec: &[u8],
) -> i32 {
    if drain.sd_max_len > 0 {
        // SAFETY: Validated non-null `sd_ptr` for `sd_max_len` bytes; borrow ends immediately.
        let sd_buf = unsafe { core::slice::from_raw_parts_mut(drain.sd_ptr, drain.sd_max_len) };
        copy_record_into_fd(sd_buf, rec, drain.sd_pad_byte);
    }
    st.clear_staging();
    let mut staged_rel = -1_i64;
    let mut staged_lc = -1_i64;
    let mut reached_eop = false;
    let (key, cur_mode, status_code) = {
        let Ok((key, conn)) =
            ensure_connector_registered(&mut st.connectors, &mut st.next_id, &st.locks, spec_bytes)
        else {
            return -1;
        };
        let fd_pad = conn.spec.padding_byte;
        let write_len = if drain.is_varying {
            rec.len().clamp(drain.fd_min_len, drain.fd_max_len)
        } else {
            drain.fd_max_len
        }
        .min(drain.fd_max_len);
        // SAFETY: Validated non-null `fd_ptr` for `fd_max_len >= 1` bytes; disjoint scope from `sd_buf`.
        let fd_buf = unsafe { core::slice::from_raw_parts_mut(drain.fd_ptr, drain.fd_max_len) };
        copy_record_into_fd(fd_buf, rec, fd_pad);
        let write_slice: &[u8] = fd_buf.get(..write_len).unwrap_or(&[]);
        let code = if let Some(callfh) = active_callfh_handler() {
            let fh_reg = ensure_connector_fh_reg(
                &mut st.fh_regs,
                &key,
                conn,
                write_slice.as_ptr() as usize as u64,
            );
            // SAFETY: `fh_reg.fcd_buf` is a pinned `FCD3` block and `write_slice` is valid.
            unsafe {
                dispatch_callfh_write(
                    callfh,
                    conn,
                    fh_reg,
                    write_slice,
                    ConnectorWriteParams {
                        adv_kind: 0,
                        adv_count: 0,
                        rel_key_in: 0,
                    },
                    &mut staged_rel,
                )
            }
        } else {
            execute_write_on_connector(
                conn,
                write_slice,
                ConnectorWriteParams {
                    adv_kind: 0,
                    adv_count: 0,
                    rel_key_in: 0,
                },
                &mut ConnectorWriteOutputs {
                    rel_key: &mut staged_rel,
                    linage_counter: &mut staged_lc,
                    end_of_page: &mut reached_eop,
                },
            )
        };
        conn.last_code = code;
        maybe_trace_write(conn, write_slice, 0, staged_rel, code);
        if is_status_success(code) {
            mark_tx_connector_dirty(&mut st.tx_checkpoints, conn);
        }
        (key, conn.active_mode, code)
    };
    st.last_rel_key = staged_rel;
    st.last_linage_counter = staged_lc;
    // SAFETY: Caller guarantees non-null `status_ptr` points to 2 writable bytes.
    unsafe { store_status_if_present(drain.status_ptr, status_code) };
    let post_rc = finalize_post_io(
        st,
        &key,
        status_code,
        cur_mode,
        PostIoDispatchSpec {
            reached_eop,
            ..PostIoDispatchSpec::plain(drain.status_ptr, 0)
        },
    );
    if post_rc == POST_IO_FATAL_ABORT {
        -1
    } else {
        0
    }
}
