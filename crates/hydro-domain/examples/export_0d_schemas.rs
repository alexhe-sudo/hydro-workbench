//! Exports Phase 0D HydroGraph IR JSON Schemas independently of `domain_schemas()`.

fn main() {
    let schemas = hydro_domain::phase_0d_schemas();
    let json = serde_json::to_string_pretty(&schemas).expect("serialize phase_0d_schemas");
    println!("{json}");
}
