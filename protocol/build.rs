//! The control plane's gRPC contract with players (`proto/`), compiled without protoc.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = "proto/dirigent/control/v1/players.proto";
    println!("cargo:rerun-if-changed={proto}");
    let fds = protox::compile([proto], ["proto"])?;
    tonic_prost_build::configure()
        .enum_attribute(
            ".dirigent.control.v1.Startup",
            "#[derive(serde::Serialize, serde::Deserialize)] #[serde(rename_all = \"snake_case\")]",
        )
        .compile_fds(fds)?;
    Ok(())
}
