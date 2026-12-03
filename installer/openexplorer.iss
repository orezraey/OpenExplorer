; Inno Setup script for the Windows installer. The release workflow builds it:
;   iscc /DAppVersion=0.1.0 /DSourceExe=path\to\openexplorer.exe /DLauncherExe=path\to\openexplorer-cli.exe /DOutputName=... installer\openexplorer.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\target\release\openexplorer.exe"
#endif
#ifndef LauncherExe
  #define LauncherExe "..\target\release\openexplorer-cli.exe"
#endif
#ifndef OutputName
  #define OutputName "OpenExplorer-setup"
#endif
; The wizard's images are PNGs, and their sizes are those of Inno Setup 6.6's wizard.
#if VER < EncodeVer(6, 6, 0)
  #error Inno Setup 6.6 or newer is needed (the wizard's images are PNGs sized for its wizard).
#endif

[Setup]
; Never change AppId: it's how an update finds the installed copy.
AppId={{6F2B3C4E-8A1D-4F5B-9C7E-2D4A6B8E0F13}
AppName=Open Explorer
AppVersion={#AppVersion}
AppPublisher=Open Explorer
AppPublisherURL=https://github.com/orezraey/OpenExplorer
DefaultDirName={autopf}\OpenExplorer
DefaultGroupName=Open Explorer
DisableProgramGroupPage=yes
; Program Files, and the search service, need an administrator.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename={#OutputName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\openexplorer.exe
UninstallDisplayName=Open Explorer
SetupIconFile=..\crates\app\assets\icon.ico
; The app icon in the wizard too, not Inno Setup's own pictures: at the top right of each page,
; and on the left of the last one. Made by wizard-images.py, one file per display scale.
WizardSmallImageFile=wizard-small-*.png
WizardImageFile=wizard-image-*.png
; An update closes a running copy first.
CloseApplications=yes
RestartApplications=no
ShowLanguageDialog=auto
; Tell Explorer and new terminals that the machine PATH changed.
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#LauncherExe}"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
; Put the app folder on the machine PATH so terminals find openexplorer-cli. Never delete this value on uninstall.
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: NeedsAddPath(ExpandConstant('{app}'))

[Icons]
Name: "{autoprograms}\Open Explorer"; Filename: "{app}\openexplorer.exe"
Name: "{autodesktop}\Open Explorer"; Filename: "{app}\openexplorer.exe"; Tasks: desktopicon

[Run]
; An update brings the search service, a copy of the app, up to the new version.
Filename: "{app}\openexplorer.exe"; Parameters: "index install"; Flags: runhidden waituntilterminated; Check: SearchServiceInstalled
; The GPU pipelines compiled once, for the person installing (Direct3D keeps them per user and
; per exe path), so the first launch reaches the GPU as later ones do. Shows nothing.
Filename: "{app}\openexplorer.exe"; Parameters: "--warm-gpu-cache"; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\openexplorer.exe"; Description: "{cm:LaunchProgram,Open Explorer}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
; The search service goes with the app. It may have been installed after the app, so this runs
; whatever was there at install time; with no service it only fails quietly.
Filename: "{app}\openexplorer.exe"; Parameters: "index uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveSearchService"
; The jobs that run the scheduled tasks with the app closed go too, every user's (all of Task
; Scheduler's "Open Explorer" folder; the administrator who uninstalls may be another user).
; With none, it does nothing.
Filename: "{app}\openexplorer.exe"; Parameters: "--remove-tasks"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveScheduledTasks"

[Code]
function SearchServiceInstalled: Boolean;
begin
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\OpenExplorerIndex');
end;

function NormalizePathEntry(Value: string): string;
begin
  Result := Lowercase(Trim(Value));
  while (Length(Result) > 1) and (Result[Length(Result)] = '\') do
    Delete(Result, Length(Result), 1);
end;

// Skip adding {app} when it is already on the machine PATH (case-insensitive, with or without trailing \).
function NeedsAddPath(Param: string): boolean;
var
  OrigPath, Target, Part: string;
  P: Integer;
begin
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Target := NormalizePathEntry(Param);
  Result := True;
  while OrigPath <> '' do
  begin
    P := Pos(';', OrigPath);
    if P > 0 then
    begin
      Part := Copy(OrigPath, 1, P - 1);
      Delete(OrigPath, 1, P);
    end
    else
    begin
      Part := OrigPath;
      OrigPath := '';
    end;
    if NormalizePathEntry(Part) = Target then
    begin
      Result := False;
      exit;
    end;
  end;
end;

// Remove only our {app} entry from the machine PATH on uninstall, leaving every other entry intact.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  OrigPath, NewPath, Target, Part: string;
  P: Integer;
  Changed: Boolean;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', OrigPath) then
    exit;
  Target := NormalizePathEntry(ExpandConstant('{app}'));
  NewPath := '';
  Changed := False;
  while OrigPath <> '' do
  begin
    P := Pos(';', OrigPath);
    if P > 0 then
    begin
      Part := Copy(OrigPath, 1, P - 1);
      Delete(OrigPath, 1, P);
    end
    else
    begin
      Part := OrigPath;
      OrigPath := '';
    end;
    if NormalizePathEntry(Part) = Target then
      Changed := True
    else if Part <> '' then
    begin
      if NewPath <> '' then
        NewPath := NewPath + ';';
      NewPath := NewPath + Part;
    end;
  end;
  if Changed then
    RegWriteExpandStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', NewPath);
end;
