//! Builds the D3D12 helpers and the optional VR history pipelines for Windows.

#[path = "../../shaders/dxc.rs"]
mod compiler;

fn vr_history_shaders() {
    let compiler = compiler::dxc();
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let reflection = "src/xr/reflections/snapshot.hlsl";
    let gi = "src/xr/gi/stereo_gi.hlsl";
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-changed=../../shaders/dxc.rs");
    println!("cargo:rerun-if-changed={reflection}");
    println!("cargo:rerun-if-changed={gi}");
    for (source, name, define) in [
        (gi, "stereo_gi.dxil", None),
        (reflection, "reflection-p35-opaque.dxil", Some("REFLECTION_ALPHA=0")),
        (reflection, "reflection-p35-alpha.dxil", Some("REFLECTION_ALPHA=1")),
    ] {
        let mut command = std::process::Command::new(&compiler);
        command.args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect"]);
        if let Some(value) = define {
            command.args(["-D", value]);
        }
        let result = command.arg(source).arg("-Fo").arg(output.join(name))
            .output().unwrap_or_else(|e| panic!("cannot start {} for {source}: {e}", compiler.display()));
        assert!(result.status.success(), "{name}: {}", String::from_utf8_lossy(&result.stderr));
    }
}

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    vr_history_shaders();
    println!("cargo:rerun-if-changed=src/vr/pd.cpp");
    println!("cargo:rerun-if-changed=src/vr/pd_list.inl");
    println!("cargo:rerun-if-changed=src/vr/pd_prepare.inl");
    println!("cargo:rustc-link-lib=d3dcompiler");
    println!("cargo:rustc-link-lib=bcrypt");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        // Avoid MSVC 17.10+ constexpr std::mutex ABI break (0xc0000005 in MSVCP140.dll!_Mtx_lock
        // on machines with Visual C++ Redistributable < 14.40).
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .file("src/vr/pd.cpp")
        .warnings(false);
    // The shim catches what its counts throw (`d3d12ma/shim.cpp`); without
    // `/EHsc` MSVC catches it but runs no destructor on the way, so a lock
    // taken by a guard stays taken. GCC and Clang unwind by default.
    // (LarpCity PR #5691.)
    if build.get_compiler().is_like_msvc() {
        build.flag("/EHsc");
    }
    build.compile("larp_d3d12ma");
    // Keep MSVC's SEH in plain C, separate from the C++ shim's /EHsc.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        cc::Build::new().file("d3d12ma/seh_guard.c").compile("larp_seh_guard");
    }
    // MinGW needs libuuid.a for D3D12MA's IID_IUnknown (PR #356).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-lib=uuid");
    }
}
