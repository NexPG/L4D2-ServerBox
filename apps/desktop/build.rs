// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

#[cfg(target_os = "windows")]
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon.ico");
    let mut resource = winres::WindowsResource::new();
    resource.set_icon(icon.to_str().expect("icon path is valid UTF-8"));
    resource.compile().expect("failed to embed Windows icon");
}

#[cfg(not(target_os = "windows"))]
fn main() {}
