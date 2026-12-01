; Inno Setup script for the PiViz Windows installer.
; Built by .github/workflows/release.yml; locally (Inno Setup 6), after `cargo build --release`:
;   powershell -ExecutionPolicy Bypass -File virtualcam\build.ps1
;   iscc /DAppVersion=0.1.0 installer\piviz.iss
; The installer lands in dist\PiViz-Setup-v<version>.exe.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\target\release\piviz.exe"
#endif

[Setup]
; Never change AppId: Windows uses it to recognise upgrades and the uninstaller.
AppId={{1C790FB9-4BD8-4D9D-988D-C247C0EFC881}
AppName=PiViz
AppVersion={#AppVersion}
AppVerName=PiViz {#AppVersion}
AppPublisher=PiViz
; Per-user install by default: no administrator rights needed.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={autopf}\PiViz
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\piviz.exe
UninstallDisplayName=PiViz
OutputDir=..\dist
OutputBaseFilename=PiViz-Setup-v{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "piviz.exe"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
; The virtual camera drivers (virtualcam\build.ps1): the scene and the raw webcam. PiViz registers
; them from its panel, as administrator, when the user asks.
Source: "..\target\virtualcam\piviz-vcam.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\virtualcam\piviz-vcam32.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\virtualcam\piviz-vcam-raw.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\virtualcam\piviz-vcam-raw32.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\virtualcam\softcam\LICENSE"; DestDir: "{app}"; DestName: "LICENSE-softcam"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\PiViz"; Filename: "{app}\piviz.exe"
Name: "{autodesktop}\PiViz"; Filename: "{app}\piviz.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\piviz.exe"; Description: "{cm:LaunchProgram,PiViz}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Unregisters the virtual cameras if they were installed, before their files go: one command, so
; one administrator prompt, like the installation from PiViz's panel.
Filename: "{cmd}"; Parameters: "/c """"{sys}\regsvr32.exe"" /s /u ""{app}\piviz-vcam.dll"" & ""{syswow64}\regsvr32.exe"" /s /u ""{app}\piviz-vcam32.dll"" & ""{sys}\regsvr32.exe"" /s /u ""{app}\piviz-vcam-raw.dll"" & ""{syswow64}\regsvr32.exe"" /s /u ""{app}\piviz-vcam-raw32.dll"""""; Verb: "runas"; Flags: shellexec runhidden waituntilterminated; RunOnceId: "UnregisterVirtualCameras"; Check: VirtualCameraRegistered

[Code]
// The CLSIDs set in virtualcam\softcam\src\softcam\softcam.cpp (scene, raw webcam).
function VirtualCameraRegistered: Boolean;
begin
  Result := RegKeyExists(HKEY_CLASSES_ROOT, 'CLSID\{4E85D5C2-1B15-470B-8B59-14BF90A1C22D}')
    or RegKeyExists(HKEY_CLASSES_ROOT, 'CLSID\{F22A11E5-92A6-4555-884F-9CA4C3DF6AC4}');
end;
