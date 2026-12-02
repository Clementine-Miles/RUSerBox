use std::{env, path::PathBuf, process::Command};

fn main() {
    let target = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if target != "android"
        && !(target == "linux" && env::var_os("CARGO_FEATURE_SDF_VALIDATION").is_some())
    {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=RUSERBOX_GLSLC");
    println!("cargo:rerun-if-env-changed=RUSERBOX_SPIRV_VAL");
    let compiler = env::var_os("RUSERBOX_GLSLC").unwrap_or_else(|| "glslc".into());
    let validator = env::var_os("RUSERBOX_SPIRV_VAL").unwrap_or_else(|| "spirv-val".into());
    let terminal_shaders = ["msdf.comp", "terminal.vert", "terminal.frag"];
    let sdf_oracle = if target == "linux" {
        &["sdf.comp", "sdf_quad.vert", "sdf_quad.frag"][..]
    } else {
        &[]
    };
    for name in terminal_shaders
        .into_iter()
        .chain(sdf_oracle.iter().copied())
    {
        let shader = format!("../assets/shaders/{name}");
        let artifact = out.join(format!("{name}.spv"));
        println!("cargo:rerun-if-changed={shader}");
        // SPIR-V 1.6 can encode literal workgroup sizes with LocalSizeId, which requires maintenance4.
        run(Command::new(&compiler)
            .args([
                "--target-env=vulkan1.3",
                "--target-spv=spv1.5",
                &shader,
                "-o",
            ])
            .arg(&artifact));
        run(Command::new(&validator)
            .args(["--target-env", "vulkan1.3"])
            .arg(artifact));
    }
}

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("failed to run {command:?}: {error}"));
    assert!(status.success(), "{command:?} returned {status}");
}
