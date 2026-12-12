//! Declared local config observation, never effective/native configuration lookup.
use dayz_config::*;
use serde_json::{Value as Json, json};
use std::{error::Error, io::Write, ops::Range, path::Path, process::ExitCode};
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn span(r: &Range<usize>) -> Json {
    json!([r.start, r.end])
}
fn string(s: &LocatedString<'_>) -> Json {
    json!({"bytes_hex":hex(s.bytes),"utf8":std::str::from_utf8(s.bytes).ok(),"encoded_span":span(&s.encoded_span)})
}
fn class(c: &DeclaredClass<'_>) -> Json {
    json!({"offset":c.offset,"entry_count":c.entry_count,"table_span":span(&c.table_span),"inheritance_spelling":string(&c.inheritance),
        "post_table_opaque":{"span":span(&c.post_table.span),"bytes_hex":hex(&c.post_table.bytes)}})
}
fn stats(s: &QueryStats) -> Json {
    json!({"visited_tables":s.visited_tables,"entries":s.entries,"array_elements":s.array_elements,"scan_bytes":s.scan_bytes,"charged_bytes":s.charged_bytes})
}
pub(super) fn audit(
    path: &Path,
    bytes: Vec<u8>,
    query: &str,
    out: &mut impl Write,
) -> Result<ExitCode, Box<dyn Error>> {
    let mut output = json!({"schema":"dayz-audit.declared-config.v1","profile":"MeasuredConfigV1","source_path":path.canonicalize()?.display().to_string(),
        "query":query,"path_encoding":"UTF-8 segments separated by literal dots; exact byte matching",
        "validation_scope":"visited local tables only","whole_file_validated":false,"native_reference_verified":false,
        "inheritance_merge_or_mount_semantics_verified":false,"range_convention":"half-open byte offsets"});
    let package = match ConfigPackage::from_bytes(bytes) {
        Ok(p) => p,
        Err(e) => {
            output["status"] = json!("RejectedSource");
            output["error"] = json!({"kind":format!("{:?}",e.kind),"span":e.span.as_ref().map(span),"message":e.message});
            return write(out, &output, false);
        }
    };
    let id = package.identity();
    output["source"] = json!({"kind":format!("{:?}",id.kind),"package_sha256":hex(&id.package_sha256),"member_sha256":hex(&id.member_sha256),
        "member_index":id.member_index,"member_name":id.member_name,"member_span":span(&id.member_span),"opaque_enum_region":span(&id.enum_region)});
    let limits = QueryLimits::default();
    output["limits"] = json!({"path_segments":limits.max_path_segments,"segment_bytes":limits.max_segment_bytes,"table_entries":limits.max_table_entries,
        "total_entries":limits.max_total_entries,"array_elements":limits.max_array_elements,"string_bytes":limits.max_string_bytes,"scan_bytes":limits.max_scan_bytes,"logical_memory_bytes":limits.max_memory_bytes});
    let mut segments = Vec::new();
    // CLI path bookkeeping is separate from the query's own logical budget.
    for segment in query.split('.') {
        if segments.len() == 64 || segment.len() > 256 {
            return Err("query path exceeds the CLI hard bound".into());
        }
        segments.try_reserve_exact(1)?;
        segments.push(segment.as_bytes());
    }
    match package.compiled_view().query_declared(&segments, limits) {
        Ok(result) => {
            let v = &result.value;
            let value = match &v.value {
                DeclaredValue::ClassRef(c) => json!({"kind":"ClassRef","class":class(c)}),
                DeclaredValue::ExternalClass => {
                    json!({"kind":"ExternalClass","body_admitted":false})
                }
                DeclaredValue::StringBytes(s) => {
                    json!({"kind":"StringBytes","bytes_hex":hex(s),"utf8":std::str::from_utf8(s).ok()})
                }
                DeclaredValue::F32Bits(bits) => {
                    json!({"kind":"F32Bits","bits":bits,"hex":format!("0x{bits:08x}")})
                }
                DeclaredValue::I32(i) => json!({"kind":"I32","value":i}),
                DeclaredValue::StringArray(items) => {
                    json!({"kind":"StringArray","items":items.iter().map(string).collect::<Vec<_>>()})
                }
                DeclaredValue::ScalarArray(items) => {
                    json!({"kind":"ScalarArray","items":items.iter().map(|item| {
                    let value = match &item.value {
                        ArrayElementValue::String(s) => json!({"kind":"StringBytes","value":string(s)}),
                        ArrayElementValue::F32Bits(bits) => json!({"kind":"F32Bits","bits":bits,"hex":format!("0x{bits:08x}")}),
                        ArrayElementValue::I32(i) => json!({"kind":"I32","value":i}),
                    };
                    json!({"encoded_span":span(&item.encoded_span),"value":value})
                }).collect::<Vec<_>>()})
                }
            };
            output["status"] = json!("DeclaredValue");
            output["value"] = value;
            output["location"] = json!({"name":string(&v.name),"record_span":span(&v.record_span),"value_span":span(&v.value_span),
                "package_record_span":span(&v.package_record_span),"package_value_span":span(&v.package_value_span)});
            output["visited_tables"] =
                json!(result.visited_tables.iter().map(class).collect::<Vec<_>>());
            output["stats"] = stats(&result.stats);
            write(out, &output, true)
        }
        Err(e) => {
            output["status"] = json!("RejectedQuery");
            output["error"] =
                json!({"kind":format!("{:?}",e.kind),"span":span(&e.span),"message":e.message});
            output["stats"] = stats(&e.stats);
            write(out, &output, false)
        }
    }
}
fn write(out: &mut impl Write, output: &Json, success: bool) -> Result<ExitCode, Box<dyn Error>> {
    serde_json::to_writer_pretty(&mut *out, output)?;
    writeln!(out)?;
    Ok(if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}
