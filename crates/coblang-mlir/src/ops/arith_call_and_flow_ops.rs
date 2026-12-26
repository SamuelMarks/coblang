//! Cohesive `arith_call_and_flow_ops` submodule for `ops`.

use super::op_kinds_and_attrs::{i64_attr, str_attr};
use super::{CobolGetReturnCodeOp, CobolOpKind, GobackMode, finish_op_build, llvm_ptr_type};
use crate::context::CobolMlirContext;
use coblang_common::Result;
use melior::ir::attribute::DenseI32ArrayAttribute;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::IntegerType;
use melior::ir::{Identifier, Location, Operation, Region, Type, Value};

impl CobolGetReturnCodeOp {
    /// Builds the `cobol.get_return_code` [`Operation`] producing `i32`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::GetReturnCode;
        let i32_ty = IntegerType::new(ctx.raw(), 32).into();
        let builder = OperationBuilder::new(kind.op_name(), location).add_results(&[i32_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.stop_run`.
#[derive(Debug)]
pub struct CobolStopRunOp<'c, 'a> {
    /// Process exit status (`i32`).
    pub status: Value<'c, 'a>,
}

impl<'c> CobolStopRunOp<'c, '_> {
    /// Builds the `cobol.stop_run` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::StopRun;
        let builder = OperationBuilder::new(kind.op_name(), location).add_operands(&[self.status]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.goback`.
#[derive(Debug)]
pub struct CobolGobackOp {
    /// `Goback` vs `ExitProgram` mode.
    pub mode: GobackMode,
}

impl CobolGobackOp {
    /// Builds the `cobol.goback` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Goback;
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&[str_attr(
            ctx,
            "mode",
            self.mode.as_str(),
        )]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.trim` (`-> (!llvm.ptr, i64)`).
#[derive(Debug)]
pub struct CobolTrimOp<'c, 'a> {
    /// Source byte pointer (`!llvm.ptr`).
    pub src_ptr: Value<'c, 'a>,
    /// Source byte length (`i64`).
    pub src_len: Value<'c, 'a>,
    /// Trim side (`Both`, `Leading`, `Trailing`).
    pub direction: coblang_rt_core::TrimDirection,
}

impl<'c> CobolTrimOp<'c, '_> {
    /// Builds the `cobol.trim` [`Operation`] producing `(!llvm.ptr, i64)`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Trim;
        let i64_ty = IntegerType::new(ctx.raw(), 64).into();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(&[self.src_ptr, self.src_len])
            .add_attributes(&[i64_attr(
                ctx,
                "direction",
                i64::from(self.direction.to_abi_code()),
            )])
            .add_results(&[llvm_ptr_type(ctx), i64_ty]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Strongly-typed C-ABI runtime target symbol for [`CobolRtDispatchOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RtDispatchTarget {
    /// `coblang_rt_move_desc`.
    MoveDesc,
    /// `coblang_rt_edit_i128_fast`.
    EditI128Fast,
    /// `coblang_rt_disp_begin`.
    DispBegin,
    /// `coblang_rt_disp_push_raw`.
    DispPushRaw,
    /// `coblang_rt_disp_push_field`.
    DispPushField,
    /// `coblang_rt_disp_push_hex`.
    DispPushHex,
    /// `coblang_rt_disp_flush`.
    DispFlush,
    /// `coblang_rt_dec_begin`.
    DecBegin,
    /// `coblang_rt_dec_push_field`.
    DecPushField,
    /// `coblang_rt_dec_push_ascii`.
    DecPushAscii,
    /// `coblang_rt_dec_neg`.
    DecNeg,
    /// `coblang_rt_dec_binop`.
    DecBinop,
    /// `coblang_rt_dec_store`.
    DecStore,
    /// `coblang_rt_dec_div_rem`.
    DecDivRem,
    /// `coblang_rt_dec_cmp`.
    DecCmp,
    /// `coblang_rt_cmp_alpha`.
    CmpAlpha,
    /// `coblang_rt_cmp_alpha_ex`.
    CmpAlphaEx,
    /// `coblang_rt_class_check`.
    ClassCheck,
    /// `coblang_rt_class_custom`.
    ClassCustom,
    /// `coblang_rt_get_switch`.
    GetSwitch,
    /// `coblang_rt_set_switch`.
    SetSwitch,
    /// `coblang_rt_init_begin`.
    InitBegin,
    /// `coblang_rt_init_push_rep`.
    InitPushRep,
    /// `coblang_rt_init_exec`.
    InitExec,
    /// `coblang_rt_check_odo`.
    CheckOdo,
    /// `coblang_rt_check_sub`.
    CheckSub,
    /// `coblang_rt_check_refmod`.
    CheckRefMod,
    /// `coblang_rt_sort_table`.
    SortTable,
    /// `coblang_rt_comm_toggle`.
    CommToggle,
    /// `coblang_rt_comm_send`.
    CommSend,
    /// `coblang_rt_comm_receive`.
    CommReceive,
    /// `coblang_rt_comm_purge`.
    CommPurge,
    /// `coblang_rt_comm_count`.
    CommCount,
    /// `coblang_rt_disp_flush_env`.
    DispFlushEnv,
    /// `coblang_rt_accept`.
    Accept,
    /// `coblang_rt_str_begin`.
    StrBegin,
    /// `coblang_rt_str_set_delim`.
    StrSetDelim,
    /// `coblang_rt_str_push_src`.
    StrPushSrc,
    /// `coblang_rt_str_exec`.
    StrExec,
    /// `coblang_rt_str_last_ptr`.
    StrLastPtr,
    /// `coblang_rt_unstr_begin`.
    UnstrBegin,
    /// `coblang_rt_unstr_push_delim`.
    UnstrPushDelim,
    /// `coblang_rt_unstr_set_delim_spec`.
    UnstrSetDelimSpec,
    /// `coblang_rt_unstr_step`.
    UnstrStep,
    /// `coblang_rt_unstr_finish`.
    UnstrFinish,
    /// `coblang_rt_unstr_tally_delta`.
    UnstrTallyDelta,
    /// `coblang_rt_unstring_byte_fast`.
    UnstrByteFast,
    /// `coblang_rt_insp_begin`.
    InspBegin,
    /// `coblang_rt_insp_clear_win`.
    InspClearWin,
    /// `coblang_rt_insp_set_win`.
    InspSetWin,
    /// `coblang_rt_insp_set_op`.
    InspSetOp,
    /// `coblang_rt_insp_push_tally`.
    InspPushTally,
    /// `coblang_rt_insp_push_replace`.
    InspPushReplace,
    /// `coblang_rt_insp_exec`.
    InspExec,
    /// `coblang_rt_insp_get_delta`.
    InspGetDelta,
    /// `coblang_rt_insp_convert`.
    InspConvert,
    /// `coblang_rt_alloc`.
    Alloc,
    /// `coblang_rt_alloc_fill_pattern`.
    AllocFillPattern,
    /// `coblang_rt_free`.
    Free,
    /// `coblang_rt_check_based`.
    CheckBased,
    /// `coblang_rt_resolve_entry`.
    ResolveEntry,
    /// `coblang_rt_resolve_external`.
    ResolveExternal,
    /// `coblang_rt_call_invoke`.
    CallInvoke,
    /// `coblang_rt_get_call_param`.
    GetCallParam,
    /// `coblang_rt_current_narg`.
    CurrentNarg,
    /// `coblang_rt_copy_cli_arg`.
    CopyCliArg,
    /// `coblang_rt_cancel_by_slice`.
    CancelBySlice,
    /// `coblang_rt_push_call_frame`.
    PushCallFrame,
    /// `coblang_rt_pop_call_frame`.
    PopCallFrame,
    /// `coblang_rt_raw_copy`.
    RawCopy,
    /// `coblang_rt_str_set_dst_spec`.
    StrSetDstSpec,
    /// `coblang_rt_utf8_refmod_off`.
    Utf8RefModOff,
    /// `coblang_rt_utf8_refmod_len`.
    Utf8RefModLen,
    /// `coblang_rt_file_open`.
    FileOpen,
    /// `coblang_rt_file_close`.
    FileClose,
    /// `coblang_rt_file_read`.
    FileRead,
    /// `coblang_rt_file_write`.
    FileWrite,
    /// `coblang_rt_file_rewrite`.
    FileRewrite,
    /// `coblang_rt_file_delete`.
    FileDelete,
    /// `coblang_rt_file_delete_physical`.
    FileDeletePhysical,
    /// `coblang_rt_file_start`.
    FileStart,
    /// `coblang_rt_file_unlock`.
    FileUnlock,
    /// `coblang_rt_file_last_rec_len`.
    FileLastRecLen,
    /// `coblang_rt_file_last_rel_key`.
    FileLastRelKey,
    /// `coblang_rt_file_last_linage_counter`.
    FileLastLinageCounter,
    /// `coblang_rt_file_fatal_abort`.
    FileFatalAbort,
    /// `coblang_rt_file_set_linage`.
    FileSetLinage,
    /// `coblang_rt_file_fh_fcd_ptr`.
    FileFhFcdPtr,
    /// `coblang_rt_file_fh_keydef_ptr`.
    FileFhKeydefPtr,
    /// `coblang_rt_decl_enter`.
    DeclEnter,
    /// `coblang_rt_decl_leave`.
    DeclLeave,
    /// `coblang_rt_sort_begin`.
    SortBegin,
    /// `coblang_rt_sort_begin_merge_stream`.
    SortBeginMergeStream,
    /// `coblang_rt_sort_release`.
    SortRelease,
    /// `coblang_rt_sort_finish_input`.
    SortFinishInput,
    /// `coblang_rt_sort_return`.
    SortReturn,
    /// `coblang_rt_sort_end`.
    SortEnd,
    /// `coblang_rt_sort_pump_using_connector`.
    SortPumpUsingConnector,
    /// `coblang_rt_sort_drain_giving_connector`.
    SortDrainGivingConnector,
    /// `coblang_rt_m20_reg_ptr`.
    M20RegPtr,
    /// `coblang_rt_m20_reg_len`.
    M20RegLen,
    /// `coblang_rt_m20_set_ns`.
    M20SetNs,
    /// `coblang_rt_m20_set_count_dst`.
    M20SetCountDst,
    /// `coblang_rt_m20_push_odo`.
    M20PushOdo,
    /// `coblang_rt_m20_xml_gen`.
    M20XmlGen,
    /// `coblang_rt_m20_json_gen`.
    M20JsonGen,
    /// `coblang_rt_m20_json_parse`.
    M20JsonParse,
    /// `coblang_rt_m20_xml_parse_begin`.
    M20XmlParseBegin,
    /// `coblang_rt_xml_parse_validated` (`WITH ENCODING` & `VALIDATING WITH` session configuration).
    M20XmlParseValidated,
    /// `coblang_rt_m20_xml_parse_feed`.
    M20XmlParseFeed,
    /// `coblang_rt_m20_xml_parse_next`.
    M20XmlParseNext,
    /// `coblang_rt_m20_xml_parse_after`.
    M20XmlParseAfter,
    /// `coblang_rt_m20_xml_parse_end`.
    M20XmlParseEnd,
    /// `coblang_rt_m20_oo_reg_class`.
    M20OoRegClass,
    /// `coblang_rt_m20_oo_reg_method`.
    M20OoRegMethod,
    /// `coblang_rt_m20_oo_self_handle`.
    M20OoSelfHandle,
    /// `coblang_rt_m20_oo_self_data_ptr`.
    M20OoSelfDataPtr,
    /// `coblang_rt_m20_oo_begin_invoke`.
    M20OoBeginInvoke,
    /// `coblang_rt_m20_oo_push_arg`.
    M20OoPushArg,
    /// `coblang_rt_m20_oo_invoke`.
    M20OoInvoke,
    /// `coblang_rt_m20_dec_push_numval`.
    M20DecPushNumval,
    /// `coblang_rt_m12_enter_module`.
    M12EnterModule,
    /// `coblang_rt_m12_leave_module`.
    M12LeaveModule,
    /// `coblang_rt_m12_begin`.
    M12Begin,
    /// `coblang_rt_m12_set_context`.
    M12SetContext,
    /// `coblang_rt_m12_pop_dec_arg`.
    M12PopDecArg,
    /// `coblang_rt_m12_push_bytes_arg`.
    M12PushBytesArg,
    /// `coblang_rt_m12_push_keyword_arg`.
    M12PushKeywordArg,
    /// `coblang_rt_m12_push_omitted_arg`.
    M12PushOmittedArg,
    /// `coblang_rt_m12_push_alg_probe`.
    M12PushAlgProbe,
    /// `coblang_rt_m12_series_begin`.
    M12SeriesBegin,
    /// `coblang_rt_m12_series_end`.
    M12SeriesEnd,
    /// `coblang_rt_m12_eval_to_dec`.
    M12EvalToDec,
    /// `coblang_rt_m12_eval_bytes`.
    M12EvalBytes,
    /// `coblang_rt_m12_format_display_dec`.
    M12FormatDisplayDec,
    /// `coblang_rt_m12_apply_refmod`.
    M12ApplyRefMod,
    /// `coblang_rt_m13_set_turn`.
    M13SetTurn,
    /// `coblang_rt_m13_last_exception_off`.
    M13LastExceptionOff,
    /// `coblang_rt_m13_set_stmt_loc`.
    M13SetStmtLoc,
    /// `coblang_rt_m13_raise`.
    M13Raise,
    /// `coblang_rt_m13_take_pending_ec`.
    M13TakePendingEc,
    /// `coblang_rt_m13_check_fatal_unhandled`.
    M13CheckFatalUnhandled,
    /// `coblang_rt_m13_propagate_raising`.
    M13PropagateRaising,
    /// `coblang_rt_dyntbl_control`.
    DynTblControl,
    /// `coblang_rt_tx_begin_apply_scope`.
    TxBeginApplyScope,
    /// `coblang_rt_tx_enroll_file`.
    TxEnrollFile,
    /// `coblang_rt_tx_enroll_ws`.
    TxEnrollWs,
    /// `coblang_rt_mcs_send`.
    McsSend,
    /// `coblang_rt_mcs_receive`.
    McsReceive,
    /// `coblang_rt_async_probe_callee`.
    AsyncProbeCallee,
    /// `coblang_rt_async_spawn_fn`.
    AsyncSpawnFn,
    /// `coblang_rt_async_wait`.
    AsyncWait,
    /// `coblang_rt_m13_enter_decl`.
    M13EnterDecl,
    /// `coblang_rt_m13_set_resume`.
    M13SetResume,
    /// `coblang_rt_m13_finish_decl`.
    M13FinishDecl,
    /// `coblang_rt_m13_debug_set_suppress`.
    M13DebugSetSuppress,
    /// `coblang_rt_m13_debug_prepare`.
    M13DebugPrepare,
    /// `coblang_rt_m13_rec_frame_begin`.
    M13RecFrameBegin,
    /// `coblang_rt_m13_rec_frame_save`.
    M13RecFrameSave,
    /// `coblang_rt_m13_rec_frame_restore`.
    M13RecFrameRestore,
    /// `coblang_rt_report_init_schema`.
    ReportInitSchema,
    /// `coblang_rt_report_config_group`.
    ReportConfigGroup,
    /// `coblang_rt_report_config_sum`.
    ReportConfigSum,
    /// `coblang_rt_report_config_sum_link`.
    ReportConfigSumLink,
    /// `coblang_rt_report_initiate`.
    ReportInitiate,
    /// `coblang_rt_report_set_dynamic_env`.
    ReportSetDynamicEnv,
    /// `coblang_rt_report_snapshot_control`.
    ReportSnapshotControl,
    /// `coblang_rt_report_begin_generate`.
    ReportBeginGenerate,
    /// `coblang_rt_report_begin_terminate`.
    ReportBeginTerminate,
    /// `coblang_rt_report_next_step`.
    ReportNextStep,
    /// `coblang_rt_report_check_after_new`.
    ReportCheckAfterNew,
    /// `coblang_rt_report_sync_sum_field`.
    ReportSyncSumField,
    /// `coblang_rt_report_submit_gate`.
    ReportSubmitGate,
    /// `coblang_rt_report_collect_line_spec`.
    ReportCollectLineSpec,
    /// `coblang_rt_report_finish_collect`.
    ReportFinishCollect,
    /// `coblang_rt_report_suppress`.
    ReportSuppress,
    /// `coblang_rt_report_after_hook`.
    ReportAfterHook,
    /// `coblang_rt_report_begin_render_line`.
    ReportBeginRenderLine,
    /// `coblang_rt_report_put_item`.
    ReportPutItem,
    /// `coblang_rt_report_finish_render_group`.
    ReportFinishRenderGroup,
    /// `coblang_rt_report_add_sum_ascii`.
    ReportAddSumAscii,
    /// `coblang_rt_screen_begin_stmt`.
    ScreenBeginStmt,
    /// `coblang_rt_screen_set_attr`.
    ScreenSetAttr,
    /// `coblang_rt_screen_stage_display_item`.
    ScreenStageDisplayItem,
    /// `coblang_rt_screen_stage_edit_item`.
    ScreenStageEditItem,
    /// `coblang_rt_screen_execute_display`.
    ScreenExecuteDisplay,
    /// `coblang_rt_screen_execute_accept`.
    ScreenExecuteAccept,
}

/// C-ABI return type classification of [`RtDispatchTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RtReturnKind {
    /// Void (`()`) return.
    Void,
    /// 32-bit integer (`i32`) status/outcome return.
    I32,
    /// 64-bit integer (`i64`) count/pointer/delta return.
    I64,
    /// Opaque `!llvm.ptr` pointer return (`ALLOCATE`, `SET ... TO ENTRY`).
    Ptr,
}

impl RtDispatchTarget {
    /// Returns the exact C-ABI symbol name exported by `coblang-rt-abi`.
    #[must_use]
    pub const fn symbol_name(self) -> &'static str {
        if let Some(sym) = self.core_or_io_symbol_name() {
            sym
        } else {
            self.milestone_symbol_name()
        }
    }

    /// Returns `Some(symbol)` for M5–M16 core, string, call, file-I/O, and sort targets.
    pub(super) const fn core_or_io_symbol_name(self) -> Option<&'static str> {
        match self {
            Self::MoveDesc => Some("coblang_rt_move_desc"),
            Self::EditI128Fast => Some("coblang_rt_edit_i128_fast"),
            Self::DispBegin => Some("coblang_rt_disp_begin"),
            Self::DispPushRaw => Some("coblang_rt_disp_push_raw"),
            Self::DispPushField => Some("coblang_rt_disp_push_field"),
            Self::DispPushHex => Some("coblang_rt_disp_push_hex"),
            Self::DispFlush => Some("coblang_rt_disp_flush"),
            Self::DecBegin => Some("coblang_rt_dec_begin"),
            Self::DecPushField => Some("coblang_rt_dec_push_field"),
            Self::DecPushAscii => Some("coblang_rt_dec_push_ascii"),
            Self::DecNeg => Some("coblang_rt_dec_neg"),
            Self::DecBinop => Some("coblang_rt_dec_binop"),
            Self::DecStore => Some("coblang_rt_dec_store"),
            Self::DecDivRem => Some("coblang_rt_dec_div_rem"),
            Self::DecCmp => Some("coblang_rt_dec_cmp"),
            Self::CmpAlpha => Some("coblang_rt_cmp_alpha"),
            Self::CmpAlphaEx => Some("coblang_rt_cmp_alpha_ex"),
            Self::ClassCheck => Some("coblang_rt_class_check"),
            Self::ClassCustom => Some("coblang_rt_class_custom"),
            Self::GetSwitch => Some("coblang_rt_get_switch"),
            Self::SetSwitch => Some("coblang_rt_set_switch"),
            Self::InitBegin => Some("coblang_rt_init_begin"),
            Self::InitPushRep => Some("coblang_rt_init_push_rep"),
            Self::InitExec => Some("coblang_rt_init_exec"),
            Self::CheckOdo => Some("coblang_rt_check_odo"),
            Self::CheckSub => Some("coblang_rt_check_sub"),
            Self::CheckRefMod => Some("coblang_rt_check_refmod"),
            Self::SortTable => Some("coblang_rt_sort_table"),
            Self::DispFlushEnv => Some("coblang_rt_disp_flush_env"),
            Self::Accept => Some("coblang_rt_accept"),
            Self::StrBegin => Some("coblang_rt_str_begin"),
            Self::StrSetDelim => Some("coblang_rt_str_set_delim"),
            Self::StrPushSrc => Some("coblang_rt_str_push_src"),
            Self::StrExec => Some("coblang_rt_str_exec"),
            Self::StrLastPtr => Some("coblang_rt_str_last_ptr"),
            Self::UnstrBegin => Some("coblang_rt_unstr_begin"),
            Self::UnstrPushDelim => Some("coblang_rt_unstr_push_delim"),
            Self::UnstrSetDelimSpec => Some("coblang_rt_unstr_set_delim_spec"),
            Self::UnstrStep => Some("coblang_rt_unstr_step"),
            Self::UnstrFinish => Some("coblang_rt_unstr_finish"),
            Self::UnstrTallyDelta => Some("coblang_rt_unstr_tally_delta"),
            Self::UnstrByteFast => Some("coblang_rt_unstring_byte_fast"),
            Self::InspBegin => Some("coblang_rt_insp_begin"),
            Self::InspClearWin => Some("coblang_rt_insp_clear_win"),
            Self::InspSetWin => Some("coblang_rt_insp_set_win"),
            Self::InspSetOp => Some("coblang_rt_insp_set_op"),
            Self::InspPushTally => Some("coblang_rt_insp_push_tally"),
            Self::InspPushReplace => Some("coblang_rt_insp_push_replace"),
            Self::InspExec => Some("coblang_rt_insp_exec"),
            Self::InspGetDelta => Some("coblang_rt_insp_get_delta"),
            Self::InspConvert => Some("coblang_rt_insp_convert"),
            Self::Alloc => Some("coblang_rt_alloc"),
            Self::AllocFillPattern => Some("coblang_rt_alloc_fill_pattern"),
            Self::Free => Some("coblang_rt_free"),
            Self::CheckBased => Some("coblang_rt_check_based"),
            Self::ResolveEntry => Some("coblang_rt_resolve_entry"),
            Self::ResolveExternal => Some("coblang_rt_resolve_external"),
            Self::CallInvoke => Some("coblang_rt_call_invoke"),
            Self::GetCallParam => Some("coblang_rt_get_call_param"),
            Self::CurrentNarg => Some("coblang_rt_current_narg"),
            Self::CopyCliArg => Some("coblang_rt_copy_cli_arg"),
            Self::CancelBySlice => Some("coblang_rt_cancel_by_slice"),
            Self::PushCallFrame => Some("coblang_rt_push_call_frame"),
            Self::PopCallFrame => Some("coblang_rt_pop_call_frame"),
            Self::RawCopy => Some("coblang_rt_raw_copy"),
            Self::StrSetDstSpec => Some("coblang_rt_str_set_dst_spec"),
            Self::Utf8RefModOff => Some("coblang_rt_utf8_refmod_off"),
            Self::Utf8RefModLen => Some("coblang_rt_utf8_refmod_len"),
            Self::FileOpen => Some("coblang_rt_file_open"),
            Self::FileClose => Some("coblang_rt_file_close"),
            Self::FileRead => Some("coblang_rt_file_read"),
            Self::FileWrite => Some("coblang_rt_file_write"),
            Self::FileRewrite => Some("coblang_rt_file_rewrite"),
            Self::FileDelete => Some("coblang_rt_file_delete"),
            Self::FileDeletePhysical => Some("coblang_rt_file_delete_physical"),
            Self::FileStart => Some("coblang_rt_file_start"),
            Self::FileUnlock => Some("coblang_rt_file_unlock"),
            Self::FileLastRecLen => Some("coblang_rt_file_last_rec_len"),
            Self::FileLastRelKey => Some("coblang_rt_file_last_rel_key"),
            Self::FileLastLinageCounter => Some("coblang_rt_file_last_linage_counter"),
            Self::FileFatalAbort => Some("coblang_rt_file_fatal_abort"),
            Self::FileSetLinage => Some("coblang_rt_file_set_linage"),
            Self::FileFhFcdPtr => Some("coblang_rt_file_fh_fcd_ptr"),
            Self::FileFhKeydefPtr => Some("coblang_rt_file_fh_keydef_ptr"),
            Self::DeclEnter => Some("coblang_rt_decl_enter"),
            Self::DeclLeave => Some("coblang_rt_decl_leave"),
            Self::SortBegin => Some("coblang_rt_sort_begin"),
            Self::SortBeginMergeStream => Some("coblang_rt_sort_begin_merge_stream"),
            Self::SortRelease => Some("coblang_rt_sort_release"),
            Self::SortFinishInput => Some("coblang_rt_sort_finish_input"),
            Self::SortReturn => Some("coblang_rt_sort_return"),
            Self::SortEnd => Some("coblang_rt_sort_end"),
            Self::SortPumpUsingConnector => Some("coblang_rt_sort_pump_using_connector"),
            Self::SortDrainGivingConnector => Some("coblang_rt_sort_drain_giving_connector"),
            _ => None,
        }
    }

    /// Returns the C-ABI symbol name for Communications, M12, M13, M18, M19, and M20 targets.
    pub(super) const fn milestone_symbol_name(self) -> &'static str {
        match self {
            Self::CommToggle => "coblang_rt_comm_toggle",
            Self::CommSend => "coblang_rt_comm_send",
            Self::CommReceive => "coblang_rt_comm_receive",
            Self::CommPurge => "coblang_rt_comm_purge",
            Self::CommCount => "coblang_rt_comm_count",
            Self::M20RegPtr => "coblang_rt_m20_reg_ptr",
            Self::M20RegLen => "coblang_rt_m20_reg_len",
            Self::M20SetNs => "coblang_rt_m20_set_ns",
            Self::M20SetCountDst => "coblang_rt_m20_set_count_dst",
            Self::M20PushOdo => "coblang_rt_m20_push_odo",
            Self::M20XmlGen => "coblang_rt_m20_xml_gen",
            Self::M20JsonGen => "coblang_rt_m20_json_gen",
            Self::M20JsonParse => "coblang_rt_m20_json_parse",
            Self::M20XmlParseBegin => "coblang_rt_m20_xml_parse_begin",
            Self::M20XmlParseValidated => "coblang_rt_xml_parse_validated",
            Self::M20XmlParseFeed => "coblang_rt_m20_xml_parse_feed",
            Self::M20XmlParseNext => "coblang_rt_m20_xml_parse_next",
            Self::M20XmlParseAfter => "coblang_rt_m20_xml_parse_after",
            Self::M20XmlParseEnd => "coblang_rt_m20_xml_parse_end",
            Self::M20OoRegClass => "coblang_rt_m20_oo_reg_class",
            Self::M20OoRegMethod => "coblang_rt_m20_oo_reg_method",
            Self::M20OoSelfHandle => "coblang_rt_m20_oo_self_handle",
            Self::M20OoSelfDataPtr => "coblang_rt_m20_oo_self_data_ptr",
            Self::M20OoBeginInvoke => "coblang_rt_m20_oo_begin_invoke",
            Self::M20OoPushArg => "coblang_rt_m20_oo_push_arg",
            Self::M20OoInvoke => "coblang_rt_m20_oo_invoke",
            Self::M20DecPushNumval => "coblang_rt_m20_dec_push_numval",
            Self::M12EnterModule => "coblang_rt_m12_enter_module",
            Self::M12LeaveModule => "coblang_rt_m12_leave_module",
            Self::M12Begin => "coblang_rt_m12_begin",
            Self::M12SetContext => "coblang_rt_m12_set_context",
            Self::M12PopDecArg => "coblang_rt_m12_pop_dec_arg",
            Self::M12PushBytesArg => "coblang_rt_m12_push_bytes_arg",
            Self::M12PushKeywordArg => "coblang_rt_m12_push_keyword_arg",
            Self::M12PushOmittedArg => "coblang_rt_m12_push_omitted_arg",
            Self::M12PushAlgProbe => "coblang_rt_m12_push_alg_probe",
            Self::M12SeriesBegin => "coblang_rt_m12_series_begin",
            Self::M12SeriesEnd => "coblang_rt_m12_series_end",
            Self::M12EvalToDec => "coblang_rt_m12_eval_to_dec",
            Self::M12EvalBytes => "coblang_rt_m12_eval_bytes",
            Self::M12FormatDisplayDec => "coblang_rt_m12_format_display_dec",
            Self::M12ApplyRefMod => "coblang_rt_m12_apply_refmod",
            Self::M13SetTurn => "coblang_rt_m13_set_turn",
            Self::M13LastExceptionOff => "coblang_rt_m13_last_exception_off",
            Self::M13SetStmtLoc => "coblang_rt_m13_set_stmt_loc",
            Self::M13Raise => "coblang_rt_m13_raise",
            Self::M13TakePendingEc => "coblang_rt_m13_take_pending_ec",
            Self::M13CheckFatalUnhandled => "coblang_rt_m13_check_fatal_unhandled",
            Self::M13PropagateRaising => "coblang_rt_m13_propagate_raising",
            Self::DynTblControl => "coblang_rt_dyntbl_control",
            Self::TxBeginApplyScope => "coblang_rt_tx_begin_apply_scope",
            Self::TxEnrollFile => "coblang_rt_tx_enroll_file",
            Self::TxEnrollWs => "coblang_rt_tx_enroll_ws",
            Self::McsSend => "coblang_rt_mcs_send",
            Self::McsReceive => "coblang_rt_mcs_receive",
            Self::AsyncProbeCallee => "coblang_rt_async_probe_callee",
            Self::AsyncSpawnFn => "coblang_rt_async_spawn_fn",
            Self::AsyncWait => "coblang_rt_async_wait",
            Self::M13EnterDecl => "coblang_rt_m13_enter_decl",
            Self::M13SetResume => "coblang_rt_m13_set_resume",
            Self::M13FinishDecl => "coblang_rt_m13_finish_decl",
            Self::M13DebugSetSuppress => "coblang_rt_m13_debug_set_suppress",
            Self::M13DebugPrepare => "coblang_rt_m13_debug_prepare",
            Self::M13RecFrameBegin => "coblang_rt_m13_rec_frame_begin",
            Self::M13RecFrameSave => "coblang_rt_m13_rec_frame_save",
            Self::M13RecFrameRestore => "coblang_rt_m13_rec_frame_restore",
            Self::ReportInitSchema => "coblang_rt_report_init_schema",
            Self::ReportConfigGroup => "coblang_rt_report_config_group",
            Self::ReportConfigSum => "coblang_rt_report_config_sum",
            Self::ReportConfigSumLink => "coblang_rt_report_config_sum_link",
            Self::ReportInitiate => "coblang_rt_report_initiate",
            Self::ReportSetDynamicEnv => "coblang_rt_report_set_dynamic_env",
            Self::ReportSnapshotControl => "coblang_rt_report_snapshot_control",
            Self::ReportBeginGenerate => "coblang_rt_report_begin_generate",
            Self::ReportBeginTerminate => "coblang_rt_report_begin_terminate",
            Self::ReportNextStep => "coblang_rt_report_next_step",
            Self::ReportCheckAfterNew => "coblang_rt_report_check_after_new",
            Self::ReportSyncSumField => "coblang_rt_report_sync_sum_field",
            Self::ReportSubmitGate => "coblang_rt_report_submit_gate",
            Self::ReportCollectLineSpec => "coblang_rt_report_collect_line_spec",
            Self::ReportFinishCollect => "coblang_rt_report_finish_collect",
            Self::ReportSuppress => "coblang_rt_report_suppress",
            Self::ReportAfterHook => "coblang_rt_report_after_hook",
            Self::ReportBeginRenderLine => "coblang_rt_report_begin_render_line",
            Self::ReportPutItem => "coblang_rt_report_put_item",
            Self::ReportFinishRenderGroup => "coblang_rt_report_finish_render_group",
            Self::ReportAddSumAscii => "coblang_rt_report_add_sum_ascii",
            Self::ScreenBeginStmt => "coblang_rt_screen_begin_stmt",
            Self::ScreenSetAttr => "coblang_rt_screen_set_attr",
            Self::ScreenStageDisplayItem => "coblang_rt_screen_stage_display_item",
            Self::ScreenStageEditItem => "coblang_rt_screen_stage_edit_item",
            Self::ScreenExecuteAccept => "coblang_rt_screen_execute_accept",
            _ => "coblang_rt_screen_execute_display",
        }
    }

    /// Returns the C-ABI return type classification ([`RtReturnKind`]) of `self`.
    #[must_use]
    pub const fn return_kind(self) -> RtReturnKind {
        match self {
            Self::DispBegin
            | Self::DecBegin
            | Self::DecNeg
            | Self::InitBegin
            | Self::StrBegin
            | Self::InspBegin
            | Self::InspClearWin
            | Self::InspPushTally
            | Self::InspPushReplace
            | Self::CancelBySlice
            | Self::RawCopy
            | Self::M20SetNs
            | Self::M20SetCountDst
            | Self::M20PushOdo
            | Self::M20XmlParseValidated
            | Self::M20XmlParseFeed
            | Self::M20OoRegClass
            | Self::M20OoRegMethod
            | Self::M20OoBeginInvoke
            | Self::M20OoPushArg
            | Self::ReportInitSchema
            | Self::ReportConfigGroup
            | Self::ReportConfigSum
            | Self::ReportConfigSumLink
            | Self::ReportSetDynamicEnv
            | Self::ReportSnapshotControl
            | Self::ReportSyncSumField
            | Self::ReportCollectLineSpec
            | Self::ReportFinishCollect
            | Self::ReportSuppress
            | Self::ReportAfterHook
            | Self::ReportPutItem
            | Self::ReportFinishRenderGroup
            | Self::ReportAddSumAscii
            | Self::ScreenBeginStmt
            | Self::ScreenSetAttr
            | Self::ScreenStageDisplayItem
            | Self::ScreenStageEditItem
            | Self::TxBeginApplyScope
            | Self::TxEnrollFile
            | Self::TxEnrollWs => RtReturnKind::Void,
            Self::StrLastPtr
            | Self::UnstrStep
            | Self::UnstrTallyDelta
            | Self::InspGetDelta
            | Self::CopyCliArg
            | Self::Utf8RefModOff
            | Self::Utf8RefModLen
            | Self::FileLastRecLen
            | Self::FileLastRelKey
            | Self::FileLastLinageCounter
            | Self::SortReturn
            | Self::M20RegLen
            | Self::M20OoSelfHandle
            | Self::M13FinishDecl
            | Self::AsyncSpawnFn => RtReturnKind::I64,
            Self::Alloc
            | Self::AllocFillPattern
            | Self::ResolveEntry
            | Self::ResolveExternal
            | Self::GetCallParam
            | Self::FileFhFcdPtr
            | Self::FileFhKeydefPtr
            | Self::M20RegPtr
            | Self::M20OoSelfDataPtr
            | Self::DynTblControl
            | Self::AsyncProbeCallee => RtReturnKind::Ptr,
            _ => RtReturnKind::I32,
        }
    }
}

/// Builder for `cobol.rt_dispatch`.
#[derive(Debug)]
pub struct CobolRtDispatchOp<'c, 'a> {
    /// Strongly-typed C-ABI runtime target.
    pub target: RtDispatchTarget,
    /// Typed SSA operands matching `target`'s ABI signature.
    pub operands: &'a [Value<'c, 'a>],
}

impl<'c> CobolRtDispatchOp<'c, '_> {
    /// Builds the `cobol.rt_dispatch` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::RtDispatch;
        let i32_ty: Type<'c> = IntegerType::new(ctx.raw(), 32).into();
        let i64_ty: Type<'c> = IntegerType::new(ctx.raw(), 64).into();
        let ptr_ty: Type<'c> = llvm_ptr_type(ctx);
        let res_slice: &[Type<'c>] = match self.target.return_kind() {
            RtReturnKind::Void => &[],
            RtReturnKind::I32 => core::slice::from_ref(&i32_ty),
            RtReturnKind::I64 => core::slice::from_ref(&i64_ty),
            RtReturnKind::Ptr => core::slice::from_ref(&ptr_ty),
        };
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(self.operands)
            .add_attributes(&[str_attr(ctx, "callee", self.target.symbol_name())])
            .add_results(res_slice);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.loop` (`PERFORM` loop owning `cond`, `body`, and `step` regions).
#[derive(Debug)]
pub struct CobolLoopOp<'c> {
    /// `"user_perform"` vs `"after_tier"`.
    pub loop_kind: &'static str,
    /// `"before"` vs `"after"`.
    pub test_pos: &'static str,
    /// Region evaluating `until` and yielding `i1` via `scf.yield`.
    pub cond_region: Region<'c>,
    /// Region executing loop body statements and ending in `scf.yield`.
    pub body_region: Region<'c>,
    /// Region executing end-of-iteration step statements and ending in `scf.yield`.
    pub step_region: Region<'c>,
}

impl<'c> CobolLoopOp<'c> {
    /// Builds the `cobol.loop` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Loop;
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_attributes(&[
                str_attr(ctx, "loop_kind", self.loop_kind),
                str_attr(ctx, "test_pos", self.test_pos),
            ])
            .add_regions([self.cond_region, self.body_region, self.step_region]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.sentence` anchoring `NEXT SENTENCE` branch targets.
#[derive(Debug)]
pub struct CobolSentenceOp<'c> {
    /// Single-block sentence body region ending in `scf.yield`.
    pub body_region: Region<'c>,
}

impl<'c> CobolSentenceOp<'c> {
    /// Builds the `cobol.sentence` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        _ = ctx;
        let kind = CobolOpKind::Sentence;
        let builder =
            OperationBuilder::new(kind.op_name(), location).add_regions([self.body_region]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.flow_exit` (`EXIT PARAGRAPH/SECTION/PERFORM [CYCLE]` or `NEXT SENTENCE`).
#[derive(Debug)]
pub struct CobolFlowExitOp {
    /// `"paragraph"`, `"section"`, `"perform_break"`, `"perform_cycle"`, or `"next_sentence"`.
    pub exit_kind: &'static str,
    /// Enclosing section's inclusive last `ProcedureId` (used when `exit_kind == "section"`).
    pub section_end: u32,
}

impl CobolFlowExitOp {
    /// Builds the `cobol.flow_exit` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build<'c>(
        self,
        ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::FlowExit;
        let builder = OperationBuilder::new(kind.op_name(), location).add_attributes(&[
            str_attr(ctx, "exit_kind", self.exit_kind),
            i64_attr(ctx, "section_end", i64::from(self.section_end)),
        ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.goto` (static `GO TO`, `GO TO ... DEPENDING ON`, or `ALTER`able `GO TO`).
#[derive(Debug)]
pub struct CobolGotoOp<'c, 'a> {
    /// Static target `ProcedureId` array (cast to `i32`).
    pub targets: &'a [i32],
    /// Optional `@__cobol_alter_<prog>_<pid>` global symbol (`""` when non-alterable).
    pub alter_slot_sym: &'a str,
    /// Optional 1-based `i32` selector value for `GO TO ... DEPENDING ON`.
    pub selector: Option<Value<'c, 'a>>,
}

impl<'c> CobolGotoOp<'c, '_> {
    /// Builds the `cobol.goto` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(self, ctx: &'c CobolMlirContext, location: Location<'c>) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Goto;
        let ops_slice: &[Value<'c, '_>] = self.selector.as_slice();
        let builder = OperationBuilder::new(kind.op_name(), location)
            .add_operands(ops_slice)
            .add_attributes(&[
                (
                    Identifier::new(ctx.raw(), "targets"),
                    DenseI32ArrayAttribute::new(ctx.raw(), self.targets).into(),
                ),
                str_attr(ctx, "alter_slot_sym", self.alter_slot_sym),
            ]);
        finish_op_build(builder, kind.op_name())
    }
}

/// Builder for `cobol.yield` yielding zero or one value from a `cobol.loop` or `cobol.sentence` region.
#[derive(Debug, Clone, Copy)]
pub struct CobolYieldOp<'c, 'a> {
    /// Optional yielded SSA value (`Some(i1)` in `cobol.loop` condition region; `None` otherwise).
    pub value: Option<Value<'c, 'a>>,
}

impl<'c> CobolYieldOp<'c, '_> {
    /// Builds the `cobol.yield` [`Operation`].
    ///
    /// # Arguments
    ///
    /// * `_ctx` - Owning [`CobolMlirContext`].
    /// * `location` - Source location.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError::MlirVerification`] if operation construction fails.
    pub fn build(
        self,
        _ctx: &'c CobolMlirContext,
        location: Location<'c>,
    ) -> Result<Operation<'c>> {
        let kind = CobolOpKind::Yield;
        let ops_slice: &[Value<'c, '_>] = self.value.as_slice();
        finish_op_build(
            OperationBuilder::new(kind.op_name(), location).add_operands(ops_slice),
            kind.op_name(),
        )
    }
}
