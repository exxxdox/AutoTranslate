fn main() {
    if cfg!(feature = "gpu-vulkan")
        && std::env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-msvc")
    {
        println!("cargo:rerun-if-changed=src/vulkan_loader.c");
        println!("cargo:rerun-if-env-changed=VULKAN_SDK");
        let sdk = std::env::var_os("VULKAN_SDK").expect("VULKAN_SDK must point to the Vulkan SDK");
        cc::Build::new()
            .file("src/vulkan_loader.c")
            .include(std::path::Path::new(&sdk).join("Include"))
            .compile("autotranslate_vulkan_loader");
        // Keep optional Vulkan imports out of the Windows process startup dependency list.
        println!("cargo:rustc-link-lib=delayimp");
        println!("cargo:rustc-link-arg-bin=auto-translate=/DELAYLOAD:vulkan-1.dll");
        println!("cargo:rustc-link-arg-bin=auto-translate=/INCLUDE:__pfnDliNotifyHook2");
    }
    tauri_build::build();
}
