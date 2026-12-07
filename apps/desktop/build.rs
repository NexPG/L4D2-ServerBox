// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

#[cfg(target_os = "windows")]
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="NexPG.L4D2ServerBox" type="win32"/>
  <description>L4D2 ServerBox</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

#[cfg(target_os = "windows")]
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon.ico");
    let mut resource = winres::WindowsResource::new();
    resource
        .set_icon(icon.to_str().expect("icon path is valid UTF-8"))
        .set("CompanyName", "NexPG")
        .set("FileDescription", "L4D2 ServerBox")
        .set("ProductName", "L4D2 ServerBox")
        .set("InternalName", "L4D2ServerBox")
        .set("OriginalFilename", "L4D2ServerBox.exe")
        .set("LegalCopyright", "Copyright (C) 2026 NexPG. GPL-3.0-only.")
        .set_manifest(MANIFEST);
    resource
        .compile()
        .expect("failed to embed Windows resources");
}

#[cfg(not(target_os = "windows"))]
fn main() {}
