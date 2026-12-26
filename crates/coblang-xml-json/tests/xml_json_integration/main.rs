//! Unified integration test binary for `coblang-xml-json`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Integration test submodule `cobol_runtime_suite`.
mod cobol_runtime_suite;
/// Integration test submodule `track_10f_xml_json_oo_abi_suite`.
mod track_10f_xml_json_oo_abi_suite;
/// Integration test submodule `xml_json_suite`.
mod xml_json_suite;
/// Integration test submodule `xml_validate_suite`.
mod xml_validate_suite;
