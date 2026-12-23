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
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\target\installer
OutputBaseFilename={#Name}-Setup-{#Version}

[Languages]
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Messages]
de.UninstalledAll=%1 wurde entfernt.%n%nIhre Einstellungen sind noch da. Sie liegen im Ordner „Tunplorer“ unter „AppData\Roaming“.

[Tasks]
Name: "search"; Description: "Schnelle Suche auf allen internen Laufwerken"; GroupDescription: "Suchdienst (läuft im Hintergrund, braucht etwa 60 MB Arbeitsspeicher je Million Dateien):"
Name: "desktop"; Description: "Symbol auf dem Desktop"; GroupDescription: "Verknüpfungen:"; Flags: unchecked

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
Filename: "{app}\tunplorer.exe"; Description: "Tunplorer starten"; Flags: nowait postinstall skipifsilent runasoriginaluser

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
      Result := 'Fehler ' + IntToStr(Code);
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
    Result := 'Der bisherige Suchdienst ließ sich nicht entfernen.' + #13#10 + Result;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Problem: String;
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('search') then
  begin
    WizardForm.StatusLabel.Caption := 'Suchdienst wird eingerichtet ...';
    Problem := RunService(ExpandConstant('{app}'), 'install');
    if Problem <> '' then
      SuppressibleMsgBox('Tunplorer ist installiert, aber ohne die schnelle Suche:' + #13#10#13#10 +
        Problem + #13#10 + 'Um es noch einmal zu versuchen, starten Sie dieses Setup erneut.', mbError, MB_OK, IDOK);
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
      SuppressibleMsgBox('Der Suchdienst ließ sich nicht entfernen, deshalb bleibt Tunplorer installiert:' + #13#10#13#10 +
        Problem, mbError, MB_OK, IDOK);
      Abort;
    end;
  end;
end;
