; Builds Tunplorer-Setup-<version>.exe, see build.ps1.

#define Name "Tunplorer"
#define Version GetVersionNumbersString("..\target\release\tunplorer.exe")
#define Version Copy(Version, 1, RPos(".", Version) - 1)
#define Service "tunplorer-service.exe"

[Setup]
; Never change: Windows recognizes the installed version by it.
AppId={{6D0B1C0E-3C53-4B7E-9B0B-6B0A5C1F7E42}
AppName={#Name}
AppVersion={#Version}
AppVerName={#Name} {#Version}
AppPublisher=Karim Mahmoudi
AppPublisherURL=https://github.com/Tunly/tunplorer
VersionInfoVersion={#Version}
DefaultDirName={autopf}\{#Name}
; The programs also run with administrator rights, so they must lie where only
; administrators can write.
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.22000
AppMutex=Global\Tunplorer
SetupIconFile=..\crates\explorer\assets\logo.ico
UninstallDisplayIcon={app}\tunplorer.exe
WizardStyle=modern dynamic
; The language of Windows, also when updating.
ShowLanguageDialog=no
UsePreviousLanguage=no
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\target\installer
OutputBaseFilename={#Name}-Setup-{#Version}

[Languages]
; The first one is for everyone whose language is not in the list.
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Messages]
en.UninstalledAll=%1 has been removed.%n%nYour settings are still there, in the folder “Tunplorer” under “AppData\Roaming”.
de.UninstalledAll=%1 wurde entfernt.%n%nIhre Einstellungen sind noch da. Sie liegen im Ordner „Tunplorer“ unter „AppData\Roaming“.

[CustomMessages]
en.Search=Fast search on all internal drives
de.Search=Schnelle Suche auf allen internen Laufwerken
en.SearchGroup=Search service (runs in the background, needs about 60 MB of memory per million files):
de.SearchGroup=Suchdienst (läuft im Hintergrund, braucht etwa 60 MB Arbeitsspeicher je Million Dateien):
en.Desktop=Icon on the desktop
de.Desktop=Symbol auf dem Desktop
en.DesktopGroup=Shortcuts:
de.DesktopGroup=Verknüpfungen:
en.Start=Start Tunplorer
de.Start=Tunplorer starten
en.Error=Error %1
de.Error=Fehler %1
en.OldService=The previous search service could not be removed.
de.OldService=Der bisherige Suchdienst ließ sich nicht entfernen.
en.SettingUp=Setting up the search service ...
de.SettingUp=Suchdienst wird eingerichtet ...
en.NoSearch=Tunplorer is installed, but without the fast search:%n%n%1%nTo try again, start this setup once more.
de.NoSearch=Tunplorer ist installiert, aber ohne die schnelle Suche:%n%n%1%nUm es noch einmal zu versuchen, starten Sie dieses Setup erneut.
en.StaysInstalled=The search service could not be removed, so Tunplorer stays installed:%n%n%1
de.StaysInstalled=Der Suchdienst ließ sich nicht entfernen, deshalb bleibt Tunplorer installiert:%n%n%1

[Tasks]
Name: "search"; Description: "{cm:Search}"; GroupDescription: "{cm:SearchGroup}"
Name: "desktop"; Description: "{cm:Desktop}"; GroupDescription: "{cm:DesktopGroup}"; Flags: unchecked

[Files]
; First, as it is needed before the installation begins.
Source: "..\target\release\{#Service}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\tunplorer.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\target\installer\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#Name}"; Filename: "{app}\tunplorer.exe"
Name: "{autodesktop}\{#Name}"; Filename: "{app}\tunplorer.exe"; Tasks: desktop

[Run]
Filename: "{app}\tunplorer.exe"; Description: "{cm:Start}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
{ Runs the service program and returns what went wrong, or nothing. }
function RunService(Folder, Command: String): String;
var
  Output: TExecOutput;
  Code, I: Integer;
begin
  Result := '';
  if not ExecAndCaptureOutput(Folder + '\{#Service}', Command, Folder, SW_HIDE, ewWaitUntilTerminated, Code, Output) then
    Result := SysErrorMessage(Code)
  else if Code <> 0 then
  begin
    for I := 0 to GetArrayLength(Output.StdErr) - 1 do
      Result := Result + Output.StdErr[I] + #13#10;
    if Result = '' then
      Result := FmtMessage(CustomMessage('Error'), [IntToStr(Code)]);
  end;
  Log('{#Service} ' + Command + ': ' + Result);
end;

{ The service cannot be replaced while it runs. This also removes it when the
  task was unchecked. Does nothing if there is none. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  ExtractTemporaryFile('{#Service}');
  Result := RunService(ExpandConstant('{tmp}'), 'uninstall');
  if Result <> '' then
    Result := CustomMessage('OldService') + #13#10 + Result;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Problem: String;
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('search') then
  begin
    WizardForm.StatusLabel.Caption := CustomMessage('SettingUp');
    Problem := RunService(ExpandConstant('{app}'), 'install');
    if Problem <> '' then
      SuppressibleMsgBox(FmtMessage(CustomMessage('NoSearch'), [Problem]), mbError, MB_OK, IDOK);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Problem: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    Problem := RunService(ExpandConstant('{app}'), 'uninstall');
    if Problem <> '' then
    begin
      SuppressibleMsgBox(FmtMessage(CustomMessage('StaysInstalled'), [Problem]), mbError, MB_OK, IDOK);
      Abort;
    end;
  end;
end;
