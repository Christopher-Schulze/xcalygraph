//! Every end-to-end test of the binary, in one test program: it links once and runs all of them on
//! one set of test threads.

mod support;

mod analysis_coverage;
mod audit_type_members;
mod bash_options;
mod budget_boundaries;
mod callback_values;
mod cli;
mod commonjs_calls;
mod component_markup;
mod constructors;
mod contract_handlers;
mod dbt_models;
mod declared_names;
mod declared_types;
mod document_sections;
mod fields;
mod filesystem_coverage;
mod former_name;
mod framework_routes;
mod go_field_shadow;
mod go_multiple_fields;
mod go_promoted_methods;
mod go_reads;
mod impact_commands;
mod incremental_updates;
mod index_corruption;
mod java_multiple_fields;
mod module_exports;
mod name_forms;
mod nested_code;
mod office_documents;
mod overload_cards;
mod partial_changes;
mod proof_chains;
mod reassigned_receivers;
mod receiver_types;
mod release_exits;
mod returned_object;
mod review_regressions;
mod rust_enum_variant_bindings;
mod rust_long_chains;
mod rust_name_resolution;
mod rust_nested_fn_method;
mod rust_test_entrypoints;
mod search_diversity;
mod service_units;
mod signature_identity;
mod trailing_comments;
mod type_members;
mod typescript_aliases;
mod typescript_forms;
mod typescript_keys;
mod value_reads;
mod web_formats;

/// Cargo no longer finds a new file here by itself, so a forgotten one would never run.
#[test]
fn every_test_file_is_part_of_this_program() -> std::io::Result<()> {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let own = std::fs::read_to_string(directory.join("end_to_end.rs"))?;
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.extension().is_some_and(|extension| extension == "rs") && name != "end_to_end" {
            assert!(
                own.lines().any(|line| line == format!("mod {name};")),
                "tests/{name}.rs is missing in tests/end_to_end.rs"
            );
        }
    }
    Ok(())
}
