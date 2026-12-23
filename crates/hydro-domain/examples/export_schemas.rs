//! cargo run -q -p hydro-domain --example export_schemas > target/domain-schemas.json
fn main() -> serde_json::Result<()> {
    serde_json::to_writer_pretty(std::io::stdout().lock(), &hydro_domain::domain_schemas())
}
