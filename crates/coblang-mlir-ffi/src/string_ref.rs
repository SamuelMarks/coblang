//! Safe `StringRef` wrapper and `MlirStringCallback` formatter bridge.

use core::ffi::c_void;
use std::marker::PhantomData;
use std::slice;
use std::str::Utf8Error;

use crate::mlir_c::MlirStringRef;

/// Lifetime-branded view over an `MlirStringRef` byte slice.
#[derive(Debug, Clone, Copy)]
pub struct StringRef<'a> {
    /// Underlying C `MlirStringRef`.
    raw: MlirStringRef,
    /// Borrow lifetime tying `raw` to its owning MLIR arena/string.
    _owner: PhantomData<&'a ()>,
}

impl<'a> StringRef<'a> {
    /// Wraps a raw `MlirStringRef` assumed valid for `'a`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Valid `MlirStringRef` returned by MLIR.
    ///
    /// # Safety
    ///
    /// `raw.data` must be either null with `raw.length == 0` or point to `raw.length` readable bytes live for `'a`.
    #[must_use]
    #[expect(
        unsafe_code,
        reason = "Audited construction of `StringRef` from a valid `MlirStringRef`."
    )]
    pub const unsafe fn from_raw(raw: MlirStringRef) -> Self {
        Self {
            raw,
            _owner: PhantomData,
        }
    }

    /// Returns the raw byte slice referenced by `self`.
    #[must_use]
    pub const fn as_bytes(&self) -> &'a [u8] {
        if self.raw.length == 0 || self.raw.data.is_null() {
            return &[];
        }
        #[expect(
            unsafe_code,
            reason = "Reconstructs `&[u8]` from non-null `MlirStringRef` data and length."
        )]
        // SAFETY: `from_raw` / `From<&str>` guarantees `self.raw.data` points to `self.raw.length` live bytes.
        unsafe {
            slice::from_raw_parts(self.raw.data.cast::<u8>(), self.raw.length)
        }
    }

    /// Interprets `self` as a UTF-8 `&str`.
    ///
    /// # Errors
    ///
    /// Returns [`Utf8Error`] if the underlying bytes are not valid UTF-8.
    pub const fn as_str(&self) -> Result<&'a str, Utf8Error> {
        std::str::from_utf8(self.as_bytes())
    }

    /// Converts `self` into a raw `MlirStringRef`.
    #[must_use]
    pub const fn to_raw(self) -> MlirStringRef {
        self.raw
    }
}

impl<'a> From<&'a str> for StringRef<'a> {
    /// Wraps `value` as a [`StringRef`].
    ///
    /// # Arguments
    ///
    /// * `value` - Borrowed UTF-8 string slice.
    fn from(value: &'a str) -> Self {
        Self {
            raw: MlirStringRef::from_str(value),
            _owner: PhantomData,
        }
    }
}

#[expect(
    unsafe_code,
    reason = "Audited `extern 'C'` callback collecting textual MLIR chunks into a `String`."
)]
/// Callback invoked by `mlirOperationPrint`, `mlirTypePrint`, and `mlirAttributePrint`.
///
/// # Arguments
///
/// * `chunk` - Printed `MlirStringRef` fragment.
/// * `user_data` - Mutable pointer to the destination `String`.
///
/// # Safety
///
/// `user_data` must point to a valid mutable `String`, and `chunk` must describe valid readable bytes.
pub(crate) unsafe extern "C" fn collect_string_callback(
    chunk: MlirStringRef,
    user_data: *mut c_void,
) {
    // SAFETY: Caller passes `&raw mut buffer` for a stack-pinned `String` and MLIR supplies a valid `chunk`.
    let out = unsafe { &mut *user_data.cast::<String>() };
    // SAFETY: `chunk` bytes are valid for the duration of the callback invocation.
    let view = unsafe { StringRef::from_raw(chunk) };
    out.push_str(&String::from_utf8_lossy(view.as_bytes()));
}
