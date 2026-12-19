; Inno Setup 6 script for Unified VMS (Windows x86_64).
; Invoked by scripts/package.py with /DMyAppVersion, /DMyNumericVersion,
; /DMyStageDir, /DMyRepoRoot, /DMyOutDir, /DMyOutputBase.

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef MyNumericVersion
  #define MyNumericVersion "0.1.0.0"
#endif
#ifndef MyOutputBase
  #define MyOutputBase "unified-vms-setup"
#endif

[Setup]
AppId={{8E3C6B72-5A4F-4D19-9E83-6C21A4F90E17}
AppName=Unified VMS
AppVersion={#MyAppVersion}
AppVerName=Unified VMS {#MyAppVersion}
AppPublisher=Unified VMS
AppPublisherURL=https://github.com/kungfufafa/unified-vms
AppSupportURL=https://github.com/kungfufafa/unified-vms/releases
AppUpdatesURL=https://github.com/kungfufafa/unified-vms/releases
VersionInfoVersion={#MyNumericVersion}
MinVersion=10.0

#if VER >= EncodeVer(6,7,0)
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UseSetupLdr=x64
#else
  #error Inno Setup 6.7.0 or newer is required so SetupLdr is x64 (PE Machine 0x8664) for in-app updater compatibility
#endif

; Per-user default (%LOCALAPPDATA%\Programs\Unified VMS) avoids UAC prompts during setup and
; in-app updates, while allowing optional all-users installs (C:\Program Files\Unified VMS).
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
DefaultDirName={autopf}\Unified VMS
UsePreviousAppDir=yes
UsePreviousPrivileges=yes
UsePreviousTasks=yes
DefaultGroupName=Unified VMS
DisableProgramGroupPage=yes
CloseApplications=force
RestartApplications=no
WizardStyle=modern
SetupIconFile={#MyRepoRoot}\packaging\icons\unified-vms.ico
UninstallDisplayIcon={app}\bin\unified-vms.exe
UninstallDisplayName=Unified VMS
Compression=lzma2/fast
SolidCompression=yes
OutputDir={#MyOutDir}
OutputBaseFilename={#MyOutputBase}

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"

; Remove previous binaries and GStreamer plugins on upgrade so stale DLLs do not accumulate.
; User database (%LOCALAPPDATA%\UnifiedVMS), Windows Credential Manager entries, and unins000.* stay intact.
[InstallDelete]
Type: filesandordirs; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\lib"
Type: filesandordirs; Name: "{app}\libexec"

[Files]
Source: "{#MyStageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Unified VMS"; Filename: "{app}\bin\unified-vms.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\Unified VMS"; Filename: "{app}\bin\unified-vms.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\bin\unified-vms.exe"; Description: "Launch Unified VMS"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if (CurUninstallStep = usUninstall) and (not UninstallSilent) then
  begin
    if MsgBox(
      'Also remove local Unified VMS accounts, camera catalog, and saved device passwords?' + #13#10 + #13#10 +
      'Exported MP4 clips in the exports folder are kept. Choose No if you plan to reinstall and keep your existing setup.',
      mbConfirmation,
      MB_YESNO or MB_DEFBUTTON2
    ) = IDYES then
    begin
      Exec(
        ExpandConstant('{app}\bin\unified-vms.exe'),
        '--reset-local-data',
        '',
        SW_HIDE,
        ewWaitUntilTerminated,
        ResultCode
      );
    end;
  end;
end;
