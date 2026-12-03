#define MyAppName "SearchyImg"
#define MyAppVersion "0.1.0"
#define MyAppExeName "searchy-img.exe"

[Setup]
AppId={{8E6BB530-AAC0-4A79-89EF-4DEA1DD91B73}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
OutputDir=.
OutputBaseFilename=searchy-img-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "addtopath"; Description: "Add SearchyImg to your user PATH"; Flags: checkedonce

[Files]
Source: "target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\onnxruntime.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "models\text-detection.rten"; DestDir: "{app}\models"; Flags: ignoreversion
Source: "models\text-recognition.rten"; DestDir: "{app}\models"; Flags: ignoreversion

[Icons]
Name: "{group}\SearchyImg Spotlight"; Filename: "cmd.exe"; Parameters: "/c ""if exist ""%USERPROFILE%\OneDrive\Pictures\Screenshots"" (""{app}\{#MyAppExeName}"" serve ""%USERPROFILE%\OneDrive\Pictures\Screenshots"" --port 7878) else (""{app}\{#MyAppExeName}"" serve ""%USERPROFILE%\Pictures\Screenshots"" --port 7878)"""; WorkingDir: "{app}"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
Filename: "cmd.exe"; Parameters: "/c ""if exist ""%USERPROFILE%\OneDrive\Pictures\Screenshots"" (""{app}\{#MyAppExeName}"" serve ""%USERPROFILE%\OneDrive\Pictures\Screenshots"" --port 7878) else (""{app}\{#MyAppExeName}"" serve ""%USERPROFILE%\Pictures\Screenshots"" --port 7878)"""; Description: "Launch SearchyImg Spotlight Server (http://localhost:7878)"; Flags: nowait postinstall skipifsilent

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
