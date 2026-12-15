use std::path::Path;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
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
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");

    // The build script runs on the host, so the target must be read from the environment.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_manifest(MANIFEST);
    res.set("ProductName", "DriveSalvage");
    res.set("FileDescription", "DriveSalvage");
    res.set("CompanyName", "DriveSalvage");
    res.set("OriginalFilename", "DriveSalvage.exe");

    let icon = Path::new("../../assets/icon.ico");
    if icon.exists() {
        if let Some(icon) = icon.to_str() {
            res.set_icon(icon);
        }
    }

    // Scoped to the app binary so unit-test executables don't demand elevation.
    // Without the manifest the app would start unelevated and could not read raw disks.
    res.compile_for("DriveSalvage")
        .expect("embedding the Windows manifest and icon failed");
}
