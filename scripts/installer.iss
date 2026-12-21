; Orbit installer for Inno Setup 6 or 7, in Portuguese and English (picked from the Windows language). Installs per user without admin rights, waits for or asks to close a running Orbit, reopens Orbit after an in-app update (/VERYSILENT /RELAUNCH=1), and on uninstall removes the startup entry and offers to delete %APPDATA%\Orbit. Built by scripts\package.ps1 with ISCC /DAppVersion=<version> /DSourceDir=<folder with Orbit.exe>.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist\Orbit"
#endif

[Setup]
AppId={{6E0C3B57-2E4B-4C8E-9F0B-7A0B6C1D5E21}
AppName=Orbit
AppVersion={#AppVersion}
AppVerName=Orbit {#AppVersion}
AppPublisherURL=https://github.com/Cameloot/orbit
AppSupportURL=https://github.com/Cameloot/orbit/issues
DefaultDirName={localappdata}\Programs\Orbit
DefaultGroupName=Orbit
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=Orbit-Setup-{#AppVersion}
SetupIconFile=..\app\orbit-desktop\assets\orbit.ico
WizardImageFile=installer\wizard.bmp,installer\wizard-2x.bmp
WizardSmallImageFile=installer\wizard-small.bmp,installer\wizard-small-2x.bmp
VersionInfoProductName=Orbit
VersionInfoVersion={#AppVersion}
UninstallDisplayIcon={app}\Orbit.exe
UninstallDisplayName=Orbit
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
SetupLogging=yes
ShowLanguageDialog=auto

[Languages]
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"; InfoBeforeFile: "installer\sobre.txt"
Name: "en"; MessagesFile: "compiler:Default.isl"; InfoBeforeFile: "installer\about.txt"

[Messages]
ptbr.WelcomeLabel1=Bem-vindo ao Orbit
ptbr.WelcomeLabel2=Este assistente vai instalar o Orbit {#AppVersion} no seu computador.%n%nCom o Orbit você assiste junto com seus amigos: compartilhe uma tela, janela ou jogo, com áudio automático ou dos aplicativos que escolher, direto de PC para PC.%n%nA instalação é só para o seu usuário e não pede permissão de administrador.
ptbr.InfoBeforeLabel=Conheça o Orbit antes de instalar:
ptbr.InfoBeforeClickLabel=Quando estiver pronto, clique em Avançar.
ptbr.FinishedHeadingLabel=Tudo pronto!
ptbr.FinishedLabel=O Orbit foi instalado e está no Menu Iniciar.%n%nPara assistir, cole o convite que seu amigo mandar. Para transmitir, crie uma sala e envie o convite.
ptbr.FinishedLabelNoIcons=O Orbit foi instalado.%n%nPara assistir, cole o convite que seu amigo mandar. Para transmitir, crie uma sala e envie o convite.
en.WelcomeLabel1=Welcome to Orbit
en.WelcomeLabel2=This will install Orbit {#AppVersion} on your computer.%n%nWith Orbit you watch together with your friends: share a screen, a window or a game, with the sound of the app you choose, straight from one PC to another.%n%nIt installs just for your user and does not ask for administrator permission.
en.InfoBeforeLabel=A quick look at Orbit before installing:
en.InfoBeforeClickLabel=When you are ready, click Next.
en.FinishedHeadingLabel=All set!
en.FinishedLabel=Orbit is installed and in the Start menu.%n%nTo watch, paste the invite your friend sends you. To stream, create a room and send the invite.
en.FinishedLabelNoIcons=Orbit is installed.%n%nTo watch, paste the invite your friend sends you. To stream, create a room and send the invite.

[CustomMessages]
ptbr.AppComments=Compartilhamento de tela privado, de PC para PC.
ptbr.DesktopIcon=Criar atalho na área de trabalho
ptbr.Shortcuts=Atalhos:
ptbr.OpenOrbit=Abrir o Orbit
ptbr.RemoveData=Remover também as configurações e os registros do Orbit?
ptbr.CloseOrbit=O Orbit está aberto. Feche-o (inclusive o ícone perto do relógio) e clique em Repetir.
en.AppComments=Private screen sharing, from PC to PC.
en.DesktopIcon=Create a desktop shortcut
en.Shortcuts=Shortcuts:
en.OpenOrbit=Open Orbit
en.RemoveData=Also remove Orbit's settings and logs?
en.CloseOrbit=Orbit is open. Close it (including the icon next to the clock) and click Retry.

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:Shortcuts}"

[Files]
Source: "{#SourceDir}\Orbit.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{userprograms}\Orbit"; Filename: "{app}\Orbit.exe"; Comment: "{cm:AppComments}"
Name: "{userdesktop}\Orbit"; Filename: "{app}\Orbit.exe"; Comment: "{cm:AppComments}"; Tasks: desktopicon

[Run]
Filename: "{app}\Orbit.exe"; Description: "{cm:OpenOrbit}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\Orbit.exe"; Flags: nowait; Check: Relaunch

[Code]
function OrbitRunning(): Boolean;
begin
  Result := CheckForMutexes('Orbit.SingleInstance');
end;

function InitializeSetup(): Boolean;
var
  Waited: Integer;
begin
  Result := True;
  if WizardSilent then
  begin
    Waited := 0;
    while OrbitRunning and (Waited < 20000) do
    begin
      Sleep(250);
      Waited := Waited + 250;
    end;
    Result := not OrbitRunning;
    exit;
  end;
  while OrbitRunning do
    if MsgBox(CustomMessage('CloseOrbit'), mbError, MB_RETRYCANCEL) = IDCANCEL then
    begin
      Result := False;
      exit;
    end;
end;

function Relaunch(): Boolean;
begin
  Result := ExpandConstant('{param:relaunch|0}') = '1';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  if CurUninstallStep = usUninstall then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Orbit');
  if CurUninstallStep = usPostUninstall then
  begin
    Data := ExpandConstant('{userappdata}\Orbit');
    if DirExists(Data) and not UninstallSilent and
       (MsgBox(CustomMessage('RemoveData'), mbConfirmation, MB_YESNO) = IDYES) then
      DelTree(Data, True, True, True);
  end;
end;
