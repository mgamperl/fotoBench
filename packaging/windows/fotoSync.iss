; Windows-Installer für fotoSync, fotoLib und fotoViewer (Inno Setup 6).
;
; Gebaut von packaging\windows\build.ps1 (lokal und im GitHub-Workflow):
;   ISCC /DAppVersion=1.2.3 /DSourceDir=<Programmdateien> /DOutputDir=<dist> fotoSync.iss
; Ergebnis: fotoSync-<Version>-windows-x64-setup.exe – der Name muss zu
; fotocore::update::installer_name passen (der Updater nimmt ihn, wenn der Programmordner
; nicht beschreibbar ist).
;
; Standard: Installation nur für den aktuellen Benutzer nach %LOCALAPPDATA%\Programs\fotoSync
; (ohne Administratorrechte). Dort kann fotoSync sich später selbst aktualisieren.
; Wer „für alle Benutzer“ wählt, bekommt Updates über diesen Installer.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\stage-windows-x64"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
; Feste AppId: Updates ersetzen dieselbe Installation (nie ändern!)
AppId={{6C1F3B9E-5A47-4E2B-9D0E-8B7F2C41A6D3}
AppName=fotoSync
AppVersion={#AppVersion}
AppVerName=fotoSync {#AppVersion}
AppPublisher=fotoSync
VersionInfoVersion={#AppVersion}
VersionInfoDescription=fotoSync, fotoLib und fotoViewer – Installer
DefaultDirName={autopf}\fotoSync
DefaultGroupName=fotoSync
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=fotoSync-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Laufende Programme (fotoSync im Tray, offene fotoLib/fotoViewer) vor dem Kopieren schließen
CloseApplications=force
CloseApplicationsFilter=*.exe,*.dll
RestartApplications=no
UninstallDisplayIcon={app}\fotosync.exe
UninstallDisplayName=fotoSync (mit fotoLib und fotoViewer)
#ifdef SetupIcon
SetupIconFile={#SetupIcon}
#endif

[Languages]
Name: "de"; MessagesFile: "compiler:Languages\German.isl"

[Tasks]
Name: "autostart"; Description: "fotoSync bei der Anmeldung starten (erkennt SD-Karten, macht Backups, sucht nach Updates)"; GroupDescription: "Hintergrunddienst:"
Name: "viewer"; Description: "fotoViewer als Bildbetrachter anmelden („Öffnen mit“ und Standard-Apps)"; GroupDescription: "Bildbetrachter:"
Name: "desktopicon"; Description: "Verknüpfung für fotoLib auf dem Desktop"; GroupDescription: "Verknüpfungen:"; Flags: unchecked
Name: "testmode"; Description: "Startmenü-Ordner „fotoBench Testmodus“ (Programme wie beim ersten Start, mit eigenen Testdaten)"; GroupDescription: "Verknüpfungen:"; Flags: unchecked

[Files]
; Alle Programmdateien (EXEs, DirectML.dll …) – derselbe Inhalt wie im Update-Paket .tar.gz
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
; Testmodus „wie beim ersten Start“ (Start, Zurücksetzen, Verknüpfungen)
Source: "fotoBench-Testmodus.ps1"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\fotoSync"; Filename: "{app}\fotosync.exe"; Comment: "SD-Karten-Import und Katalog-Backup"
Name: "{autoprograms}\fotoLib"; Filename: "{app}\fotolib.exe"; Comment: "Fotos sichten, vergleichen und bewerten"
Name: "{autoprograms}\fotoViewer"; Filename: "{app}\fotoviewer.exe"; Comment: "Schneller Bildbetrachter"
Name: "{autoprograms}\fujiSims"; Filename: "{app}\fujisims.exe"; Comment: "Fuji-Looks sammeln und auf die Kamera speichern"
Name: "{autodesktop}\fotoLib"; Filename: "{app}\fotolib.exe"; Tasks: desktopicon
; Testmodus: eigene Daten unter %LOCALAPPDATA%\fotoSync-test, die echten bleiben unberührt
Name: "{autoprograms}\fotoBench Testmodus\fotoLib (Testmodus)"; Filename: "{app}\fotolib.exe"; Parameters: "--fresh"; Comment: "fotoLib wie beim ersten Start, mit eigenen Testdaten"; Tasks: testmode
Name: "{autoprograms}\fotoBench Testmodus\fotoSync (Testmodus)"; Filename: "{app}\fotosync.exe"; Parameters: "--fresh"; Comment: "fotoSync wie beim ersten Start, mit eigenen Testdaten"; Tasks: testmode
Name: "{autoprograms}\fotoBench Testmodus\fotoViewer (Testmodus)"; Filename: "{app}\fotoviewer.exe"; Parameters: "--fresh"; Comment: "fotoViewer mit eigenen Testdaten"; Tasks: testmode
Name: "{autoprograms}\fotoBench Testmodus\Testordner zurücksetzen"; Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\fotoBench-Testmodus.ps1"" -Zuruecksetzen"; Comment: "Löscht die Testdaten (nur %LOCALAPPDATA%\fotoSync-test)"; Tasks: testmode

[Run]
; Autostart über fotoSync selbst eintragen, damit Konfiguration und Registry übereinstimmen
; (fotoSync setzt den Eintrag bei jedem Start nach seiner Einstellung „Autostart“).
Filename: "{app}\fotosync.exe"; Parameters: "--autostart on"; Tasks: autostart; Flags: runhidden waituntilterminated
Filename: "{app}\fotosync.exe"; Parameters: "--autostart off"; Tasks: not autostart; Flags: runhidden waituntilterminated
Filename: "{app}\fotoviewer.exe"; Parameters: "--register --quiet"; Tasks: viewer; Flags: runhidden waituntilterminated
Filename: "{app}\fotoviewer.exe"; Parameters: "--unregister --quiet"; Tasks: not viewer; Flags: runhidden waituntilterminated
; Nach dem Installieren: fotoSync starten (bei stiller Installation durch den Updater immer)
Filename: "{app}\fotosync.exe"; Description: "fotoSync jetzt starten"; Flags: nowait postinstall skipifsilent
Filename: "{app}\fotosync.exe"; Flags: nowait; Check: WizardSilent

[UninstallRun]
; fotoSync beenden, sonst bleiben die Dateien gesperrt. Ein laufender Sync löscht auf der
; Karte erst nach geprüfter Kopie – ein Abbruch verliert also keine Fotos.
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM fotosync.exe"; Flags: runhidden; RunOnceId: "StopFotoSync"
Filename: "{app}\fotosync.exe"; Parameters: "--autostart off"; Flags: runhidden waituntilterminated; RunOnceId: "AutostartOff"
Filename: "{app}\fotoviewer.exe"; Parameters: "--unregister --quiet"; Flags: runhidden waituntilterminated; RunOnceId: "ViewerOff"

[UninstallDelete]
; Reste des Updaters (alte EXEs, die beim Austausch noch liefen)
Type: files; Name: "{app}\*.old-update*"
Type: files; Name: "{app}\*.new-update"
; Konfiguration, Library-Datenbank und Fotos bleiben erhalten (%APPDATA%\fotoSync).
