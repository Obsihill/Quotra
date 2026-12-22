#ifndef AppVersion
  #error AppVersion is required
#endif
#ifndef PublishDir
  #error PublishDir is required
#endif

[Setup]
AppId={{B8ED5F53-6679-4C2C-B6D4-7C6B59AC4B6E}
AppName=Quotra
AppVersion={#AppVersion}
AppPublisher=Quotra
DefaultDirName={localappdata}\Programs\Quotra
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.22000
DisableProgramGroupPage=yes
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no
OutputBaseFilename=Quotra-Rust-Setup-{#AppVersion}-win-x64
VersionInfoVersion={#AppVersion}.0
SetupIconFile=..\..\rust\crates\quotra-widget\assets\Quotra.ico
UninstallDisplayIcon={app}\quotra-widget.exe

[Files]
Source: "..\..\rust\tools\release\notify-update.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PublishDir}\*"; DestDir: "{app}"; Excludes: "WindowsAppRuntimeInstall.exe"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#PublishDir}\WindowsAppRuntimeInstall.exe"; Flags: dontcopy

[InstallDelete]
Type: files; Name: "{app}\check-update.ps1"
Type: files; Name: "{app}\QuotraWinUI.exe"

[Icons]
Name: "{autoprograms}\Quotra"; Filename: "{app}\quotra-widget.exe"; WorkingDir: "{app}"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Quotra"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "QuotraRust"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\quotra-widget.exe"; Description: "Launch Quotra"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\quotra-statusline-cli.exe"; Parameters: "remove-auto"; Flags: runhidden waituntilterminated skipifdoesntexist; RunOnceId: "QuotraRemoveClaudeStatusLine"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExitCode: Integer;
begin
  Result := '';
  ExtractTemporaryFile('WindowsAppRuntimeInstall.exe');
  if not Exec(ExpandConstant('{tmp}\WindowsAppRuntimeInstall.exe'), '--quiet', '', SW_HIDE, ewWaitUntilTerminated, ExitCode) then
    Result := 'Could not start the Windows App Runtime installer.'
  else if ExitCode <> 0 then
    Result := Format('Windows App Runtime setup failed (%d).', [ExitCode]);
end;
