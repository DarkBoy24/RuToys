//! Windows Search (`SystemIndex`) backend over OLE DB (CollatorDSO).
//!
//! # Query safety trade-off
//!
//! `Search.CollatorDSO` does not implement `ICommandWithParameters`, so true SQL parameter
//! binding is not available for Windows Search queries. Instead user input is passed
//! through a strict token whitelist (Unicode alphanumerics plus `_`, `-`, `.`; everything
//! else is discarded, tokens are length/quantity bounded) before it is placed inside the
//! quoted `CONTAINS` term syntax. Quotes, backslashes, spaces-as-syntax and all SQL
//! metacharacters can never reach the statement. The only interpolated values are the
//! whitelisted tokens and a clamped integer `TOP` limit.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::PathBuf;

use windows::Win32::Storage::IndexServer::DBID;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Search::{
    DB_S_ENDOFROWSET, DBACCESSOR_ROWDATA, DBBINDING, DBMEMOWNER_CLIENTOWNED, DBPART_LENGTH,
    DBPART_STATUS, DBPART_VALUE, DBPROP, DBPROP_INIT_PROVIDERSTRING, DBPROPOPTIONS_REQUIRED,
    DBPROPSET, DBSTATUS_S_OK, DBTYPE_WSTR, HACCESSOR, IAccessor, ICommand, ICommandText,
    IDBCreateCommand, IDBCreateSession, IDBInitialize, IDBProperties, IRowset,
};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VariantClear,
};
use windows::core::BSTR;
use windows::core::{GUID, IUnknown, Interface, PCWSTR};

use crate::search::cancellation::CancellationToken;
use crate::utils::to_wide_null;

// `Search.CollatorDSO` class ID ({9E175B8B-F52A-11D8-B9A5-505054503030}).
const CLSID_COLLATOR_DSO: GUID = GUID::from_u128(0x9e175b8b_f52a_11d8_b9a5_505054503030);
// DBPROPSET_DBINIT ({C8B522BC-5CF3-11CE-ADE5-00AA0044773D}).
const DBPROPSET_DBINIT: GUID = GUID::from_u128(0xc8b522bc_5cf3_11ce_ade5_00aa0044773d);
// DBGUID_SQL ({C8B522D7-5CF3-11CE-ADE5-00AA0044773D}).
const DBGUID_SQL: GUID = GUID::from_u128(0xc8b522d7_5cf3_11ce_ade5_00aa0044773d);

const MAX_TOKENS: usize = 4;
const MAX_TOKEN_CHARS: usize = 48;
const MAX_QUERY_RESULTS: usize = 64;
const MAX_NAME_UNITS: usize = 520;
const MAX_PATH_UNITS: usize = 1024;
const ROWS_PER_FETCH: usize = 8;

/// One raw hit returned by Windows Search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsSearchHit {
    pub name: String,
    pub path: PathBuf,
}

/// Sanitizes a user query into at most [`MAX_TOKENS`] ASCII/Unicode filename terms and
/// builds a bounded `SystemIndex` query. Returns `None` if no usable term remains.
pub fn build_contains_query(raw_query: &str, limit: usize) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    for piece in raw_query.split_whitespace() {
        if tokens.len() >= MAX_TOKENS {
            break;
        }
        let mut token = String::new();
        let mut has_alphanumeric = false;
        for ch in piece.chars() {
            if token.chars().count() >= MAX_TOKEN_CHARS {
                break;
            }
            if ch.is_alphanumeric() {
                has_alphanumeric = true;
                token.push(ch);
            } else if matches!(ch, '_' | '-' | '.') && !token.is_empty() {
                token.push(ch);
            }
            // Every other character (quotes, backslashes, operators, parens, wildcards)
            // is deliberately dropped.
        }
        let trimmed = token.trim_matches(|c: char| matches!(c, '_' | '-' | '.'));
        if has_alphanumeric && !trimmed.is_empty() {
            tokens.push(trimmed.to_string());
        }
    }
    if tokens.is_empty() {
        return None;
    }
    let limit = limit.clamp(1, MAX_QUERY_RESULTS);
    let terms = tokens
        .iter()
        .map(|token| format!("\"{token}*\""))
        .collect::<Vec<_>>()
        .join(" AND ");
    Some(format!(
        "SELECT TOP {limit} System.ItemNameDisplay, System.ItemPathDisplay \
         FROM SystemIndex WHERE CONTAINS(System.FileName, '{terms}')"
    ))
}

struct ComInit {
    should_uninit: bool,
}

impl ComInit {
    fn new() -> Result<Self, String> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        match result.ok() {
            Ok(()) => Ok(Self {
                should_uninit: true,
            }),
            Err(err) if err.code().0 == 0x8001_0106u32 as i32 => {
                // RPC_E_CHANGED_MODE: COM is already initialized with another model on this
                // thread; interfaces can still be used on an MTA-created host thread.
                Ok(Self {
                    should_uninit: false,
                })
            }
            Err(err) => Err(format!("CoInitializeEx failed: {err}")),
        }
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

#[repr(C)]
struct RowBuffer {
    name: [u16; MAX_NAME_UNITS],
    path: [u16; MAX_PATH_UNITS],
    // DBLENGTH is 64-bit on x64 OLE DB; lengths must be 8-byte aligned.
    name_len: u64,
    path_len: u64,
    name_status: u32,
    path_status: u32,
}

impl Default for RowBuffer {
    fn default() -> Self {
        Self {
            name: [0; MAX_NAME_UNITS],
            path: [0; MAX_PATH_UNITS],
            name_len: 0,
            path_len: 0,
            name_status: 0,
            path_status: 0,
        }
    }
}

fn make_binding(
    ordinal: usize,
    value_offset: usize,
    len_offset: usize,
    status_offset: usize,
    max_bytes: usize,
) -> DBBINDING {
    let mut binding: DBBINDING = unsafe { std::mem::zeroed() };
    binding.iOrdinal = ordinal;
    binding.obValue = value_offset;
    binding.obLength = len_offset;
    binding.obStatus = status_offset;
    binding.dwPart = (DBPART_VALUE.0 | DBPART_LENGTH.0 | DBPART_STATUS.0) as u32;
    binding.dwMemOwner = DBMEMOWNER_CLIENTOWNED.0 as u32;
    binding.eParamIO = 0;
    binding.cbMaxLen = max_bytes;
    binding.dwFlags = 0;
    binding.wType = DBTYPE_WSTR.0 as u16;
    binding.bPrecision = 0;
    binding.bScale = 0;
    binding
}

fn make_init_variant(value: &str) -> VARIANT {
    let inner = VARIANT_0_0 {
        vt: VT_BSTR,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 {
            bstrVal: ManuallyDrop::new(BSTR::from(value)),
        },
    };
    let mut variant = VARIANT::default();
    variant.Anonymous = VARIANT_0 {
        Anonymous: ManuallyDrop::new(inner),
    };
    variant
}

fn decode_wide_field(buffer: &[u16], byte_len: u64, status: u32) -> String {
    if status != DBSTATUS_S_OK.0 as u32 {
        return String::new();
    }
    let mut units = (byte_len as usize) / 2;
    if units == 0 || units > buffer.len() {
        units = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    } else if let Some(nul) = buffer[..units].iter().position(|&c| c == 0) {
        units = nul;
    }
    String::from_utf16_lossy(&buffer[..units])
}

struct RowsetResources<'a> {
    accessor: &'a IAccessor,
    haccessor: HACCESSOR,
}

impl Drop for RowsetResources<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.accessor.ReleaseAccessor(self.haccessor, None);
        }
    }
}

/// Queries the Windows Search index. The caller runs this on a worker thread; cancellation
/// is checked between fetched rows, and `TOP` bounds total work.
pub fn query_windows_search(
    raw_query: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<WindowsSearchHit>, String> {
    if cancel.is_cancelled() {
        return Ok(Vec::new());
    }
    let Some(sql) = build_contains_query(raw_query, limit) else {
        return Ok(Vec::new());
    };

    let _com = ComInit::new()?;

    // Connect to the Windows Search OLE DB provider. `Application=Windows` selects the
    // SystemIndex catalog used by the shell and Start menu.
    let sql_wide = to_wide_null(&sql);
    let provider_string = "Application=Windows";

    unsafe {
        let data_source: IDBInitialize =
            CoCreateInstance(&CLSID_COLLATOR_DSO, None::<&IUnknown>, CLSCTX_INPROC_SERVER)
                .map_err(|err| format!("failed to create CollatorDSO: {err}"))?;

        let mut prop: DBPROP = std::mem::zeroed();
        prop.dwPropertyID = DBPROP_INIT_PROVIDERSTRING.0 as u32;
        prop.dwOptions = DBPROPOPTIONS_REQUIRED.0 as u32;
        prop.colid = DBID::default();
        prop.vValue = make_init_variant(provider_string);
        let mut propset = DBPROPSET {
            rgProperties: &raw mut prop,
            cProperties: 1,
            guidPropertySet: DBPROPSET_DBINIT,
        };
        let db_properties: IDBProperties = data_source
            .cast()
            .map_err(|err| format!("CollatorDSO has no IDBProperties: {err}"))?;
        let set_result = db_properties.SetProperties(Some(std::slice::from_mut(&mut propset)));
        // Free the BSTR inside our local VARIANT now that SetProperties has returned.
        let _ = VariantClear(&raw mut prop.vValue);
        let _ = &mut propset;
        set_result.map_err(|err| format!("failed to configure CollatorDSO: {err}"))?;

        data_source
            .Initialize()
            .map_err(|err| format!("failed to initialize CollatorDSO: {err}"))?;

        let create_session: IDBCreateSession = data_source
            .cast()
            .map_err(|err| format!("CollatorDSO has no IDBCreateSession: {err}"))?;
        let session_unknown = create_session
            .CreateSession(None::<&IUnknown>, &IDBCreateCommand::IID)
            .map_err(|err| format!("failed to create search session: {err}"))?;
        let create_command: IDBCreateCommand = session_unknown
            .cast()
            .map_err(|err| format!("failed to open command factory: {err}"))?;
        let command_unknown = create_command
            .CreateCommand(None::<&IUnknown>, &ICommandText::IID)
            .map_err(|err| format!("failed to create search command: {err}"))?;
        let command_text: ICommandText = command_unknown
            .cast()
            .map_err(|err| format!("failed to open command text: {err}"))?;

        command_text
            .SetCommandText(&DBGUID_SQL, PCWSTR(sql_wide.as_ptr()))
            .map_err(|err| format!("failed to set search command text: {err}"))?;
        let command: ICommand = command_text
            .cast()
            .map_err(|err| format!("failed to query ICommand: {err}"))?;

        let mut rowset_unknown: Option<IUnknown> = None;
        command
            .Execute(
                None::<&IUnknown>,
                &IRowset::IID,
                None,
                None,
                Some(&raw mut rowset_unknown),
            )
            .map_err(|err| format!("Windows Search query failed: {err}"))?;
        let rowset: IRowset = rowset_unknown
            .ok_or_else(|| "Windows Search returned no rowset".to_string())?
            .cast()
            .map_err(|err| format!("failed to open rowset: {err}"))?;

        let bindings = [
            make_binding(
                1,
                std::mem::offset_of!(RowBuffer, name),
                std::mem::offset_of!(RowBuffer, name_len),
                std::mem::offset_of!(RowBuffer, name_status),
                MAX_NAME_UNITS * 2,
            ),
            make_binding(
                2,
                std::mem::offset_of!(RowBuffer, path),
                std::mem::offset_of!(RowBuffer, path_len),
                std::mem::offset_of!(RowBuffer, path_status),
                MAX_PATH_UNITS * 2,
            ),
        ];
        let mut haccessor = HACCESSOR(0);
        let accessor: IAccessor = rowset
            .cast()
            .map_err(|err| format!("rowset has no IAccessor: {err}"))?;
        accessor
            .CreateAccessor(
                DBACCESSOR_ROWDATA.0 as u32,
                bindings.len(),
                bindings.as_ptr(),
                std::mem::size_of::<RowBuffer>(),
                &raw mut haccessor,
                None,
            )
            .map_err(|err| format!("failed to create row accessor: {err}"))?;

        let _resources = RowsetResources {
            accessor: &accessor,
            haccessor,
        };

        let mut hits: Vec<WindowsSearchHit> = Vec::new();
        let mut buffer = RowBuffer::default();
        let mut done = false;
        while !done && hits.len() < limit {
            if cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            // IRowset::GetNextRows returns a provider-allocated `HROW*` array via an out
            // pointer (the windows crate wrapper models this parameter incorrectly, so the
            // vtable is called directly here). The array must be freed with CoTaskMemFree.
            let mut obtained: usize = 0;
            let mut row_handles: *mut usize = std::ptr::null_mut();
            let hr = (Interface::vtable(&rowset).GetNextRows)(
                Interface::as_raw(&rowset),
                0,
                0,
                ROWS_PER_FETCH as isize,
                &raw mut obtained,
                &raw mut row_handles,
            );
            if hr == DB_S_ENDOFROWSET {
                break;
            }
            hr.ok()
                .map_err(|err| format!("failed to fetch search rows: {err}"))?;
            if obtained == 0 || row_handles.is_null() {
                if !row_handles.is_null() {
                    CoTaskMemFree(Some(row_handles.cast()));
                }
                break;
            }
            let handles = std::slice::from_raw_parts(row_handles, obtained);
            let process_result: Result<(), String> = (|| {
                for &handle in handles {
                    if cancel.is_cancelled() {
                        return Err("cancelled".to_string());
                    }
                    buffer = RowBuffer::default();
                    rowset
                        .GetData(handle, haccessor, (&raw mut buffer).cast::<c_void>())
                        .map_err(|err| format!("failed to read search row: {err}"))?;
                    let name = decode_wide_field(&buffer.name, buffer.name_len, buffer.name_status);
                    let path = decode_wide_field(&buffer.path, buffer.path_len, buffer.path_status);
                    let path = PathBuf::from(path.trim_end_matches('\0'));
                    if name.is_empty() || !path.is_absolute() {
                        continue;
                    }
                    hits.push(WindowsSearchHit { name, path });
                    if hits.len() >= limit {
                        done = true;
                        break;
                    }
                }
                Ok(())
            })();
            let release = rowset.ReleaseRows(
                obtained,
                row_handles,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            CoTaskMemFree(Some(row_handles.cast()));
            if let Err(err) = process_result {
                if err == "cancelled" {
                    return Ok(Vec::new());
                }
                return Err(err);
            }
            release.map_err(|err| format!("failed to release search rows: {err}"))?;
        }

        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_allowlists_tokens_and_bounds_everything() {
        let sql = build_contains_query("  ReadMe  notes ", 8).unwrap();
        assert_eq!(
            sql,
            "SELECT TOP 8 System.ItemNameDisplay, System.ItemPathDisplay \
             FROM SystemIndex WHERE CONTAINS(System.FileName, '\"ReadMe*\" AND \"notes*\"')"
        );

        // Clamps the TOP count.
        let high = build_contains_query("report", 10_000).unwrap();
        assert!(high.starts_with("SELECT TOP 64 "));

        // Empty or punctuation-only queries never reach the backend.
        assert!(build_contains_query("", 8).is_none());
        assert!(build_contains_query("   ", 8).is_none());
        assert!(build_contains_query("\"'''*()\\", 8).is_none());
        assert!(build_contains_query("%_%", 8).is_none());
    }

    #[test]
    fn builder_cannot_be_injected_with_quotes_operators_or_sql() {
        for attack in [
            "foo\" OR \"bar",
            "a' OR 1=1 --",
            "x'); DROP TABLE SystemIndex; --",
            "report*) OR CONTAINS(*",
            "abc\\\"def",
            "name:winver",
        ] {
            let sql = build_contains_query(attack, 8).unwrap();
            // Exactly one statement, no semicolons, no user-supplied quotes outside the
            // single quoted CONTAINS literal, and no raw comment markers.
            assert!(!sql.contains(';'), "{sql}");
            let contains_part = sql.split("CONTAINS(System.FileName, '").nth(1).unwrap();
            let inner = contains_part.split("')").next().unwrap();
            assert!(
                inner
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '*' | '"' | ' ')),
                "{inner}"
            );
            assert!(!inner.contains("''"), "{inner}");
            // Only the generated `"term*"` quoting can occur.
            assert_eq!(inner.matches('"').count() % 2, 0, "{inner}");
            assert!(!inner.contains("\\"), "{inner}");
        }
    }

    #[test]
    fn builder_limits_token_count_and_length() {
        let long = "a".repeat(200);
        let sql = build_contains_query(&format!("{long} b c d e f"), 8).unwrap();
        assert!(sql.contains(&format!("\"{}*\"", "a".repeat(MAX_TOKEN_CHARS))));
        assert!(sql.contains("\"b*\""));
        assert!(sql.contains("\"d*\""));
        assert!(!sql.contains("\"e*\""));
    }

    #[test]
    fn builder_keeps_unicode_letters() {
        let sql = build_contains_query("Café", 4).unwrap();
        assert!(sql.contains("\"Café*\""));
    }

    #[test]
    #[ignore = "requires the Windows Search service and a populated SystemIndex"]
    fn live_query_smoke() {
        let cancel = CancellationToken::new();
        let result = query_windows_search("readme", 5, &cancel);
        let hits = result.expect("Windows Search query should succeed");
        assert!(hits.len() <= 5);
        for hit in hits {
            assert!(hit.path.is_absolute());
        }
    }
}
