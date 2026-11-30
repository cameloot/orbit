# Orbit

[English](README.md)

O Orbit serve para assistir à tela de um amigo como se vocês estivessem lado a lado. Uma pessoa cria a sala e manda o convite; quem entra pode compartilhar uma tela, uma janela ou um jogo, com o som do aplicativo que escolher. O vídeo vai direto de um PC para os outros pela rede privada de vocês, sem conta e sem servidor no meio do caminho.

Ele só compartilha tela. Não tem chat de voz e nunca mexe no microfone, não manda dados de uso para lugar nenhum e ninguém que esteja assistindo consegue controlar o seu computador.

## Download

**[Orbit para Windows (instalador)](https://github.com/Cameloot/orbit/releases/latest/download/Orbit-Setup.exe)**

Todas as versões ficam na [página de releases](https://github.com/Cameloot/orbit/releases), com um zip portátil e o SHA-256 do instalador, caso você queira conferir o arquivo antes de abrir. A instalação é só para o seu usuário e não pede permissão de administrador.

Precisa de Windows 10 (1903 ou mais novo) ou Windows 11, 64 bits. No Windows 11 e no Windows 10 atualizado (2004 ou mais novo) o Orbit manda só o som dos aplicativos que você escolher; em Windows 10 mais antigo vai tudo o que toca num dispositivo de saída, que fica fora da transmissão enquanto um app de conversa (Discord, Teams…) toca nele. Todo mundo da sala tem que estar na mesma versão do Orbit e na mesma rede privada (Radmin VPN, Tailscale, ZeroTier...), a não ser que o anfitrião tenha aberto a sala pela internet.

### Pela linha de comando

No PowerShell, sem precisar de administrador. Ele baixa o instalador mais recente da página de releases, confere com o SHA-256 publicado e instala sem perguntas ([veja o script](scripts/install.ps1)):

```powershell
irm https://raw.githubusercontent.com/Cameloot/orbit/main/scripts/install.ps1 | iex
```

Com o winget, assim que o pacote for aceito no catálogo do winget:

```
winget install Cameloot.Orbit
```

### "O Windows protegeu o computador" ou aviso do antivírus

Ao abrir o instalador, o Windows pode mostrar uma tela azul **"O Windows protegeu o computador"** (SmartScreen), e alguns antivírus podem desconfiar dele. Isso é esperado para um app novo de um projeto pequeno, e não quer dizer que o arquivo tenha vírus:

- O Windows confia nos programas pela **reputação**: arquivos assinados com um certificado de assinatura de código (pago) e baixados por muita gente durante bastante tempo. O Orbit é novo e ainda não tem assinatura, então o Windows só não o conhece.
- Alguns antivírus também desconfiam do que qualquer app de compartilhar tela faz por natureza: capturar a tela e o som de outros programas e abrir uma conexão de rede.

Para abrir mesmo assim: clique em **Mais informações** e depois em **Executar assim mesmo**. Se preferir conferir antes, compare o SHA-256 do instalador com o da página de releases (`Get-FileHash Orbit-Setup.exe` no PowerShell), leia o código ou compile você mesmo (abaixo).

### Como o instalador é feito

Ninguém gera o instalador no próprio PC. Tudo acontece em público, a partir do código deste repositório:

1. Uma tag de versão (como `v0.19.0`) inicia o [workflow de Release](.github/workflows/release.yml) no GitHub Actions, numa máquina Windows limpa do próprio GitHub.
2. Ele confere se a tag bate com a versão do `Cargo.toml` e compila o Orbit a partir do código com `cargo build --release` ([scripts/package.ps1](scripts/package.ps1)).
3. O [Inno Setup](https://jrsoftware.org/isinfo.php) empacota o `Orbit.exe` e o runtime do Visual C++ no instalador, seguindo o [scripts/installer.iss](scripts/installer.iss). Ele instala só para o seu usuário (sem administrador), com desinstalador nas Configurações do Windows.
4. O workflow calcula o SHA-256 do instalador e assina o arquivo de atualização (`orbit-update.txt`) com a chave Ed25519 do projeto, que só existe como segredo do repositório. O Orbit só instala uma atualização quando essa assinatura confere.
5. Tudo vai para um rascunho de release, que o mantenedor revisa antes de publicar.

Qualquer pessoa pode abrir o log do Actions de uma versão e ver cada passo, ou rodar o `scripts/package.ps1` e obter o mesmo programa.

### Code signing policy (política de assinatura)

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org): assinatura de código gratuita pela SignPath (pedido em análise; até ser aprovado, as versões saem sem assinatura). Quem pode assinar, o que é assinado e a política de privacidade: [CODE_SIGNING.md](CODE_SIGNING.md). O Orbit não coleta nenhum dado: [PRIVACY.md](PRIVACY.md).

## Imagens

<p align="center">
  <img src="docs/screenshots/home.png" alt="Tela inicial" width="800">
</p>

| Sala | Entrar em sala |
|---|---|
| <img src="docs/screenshots/room.png" alt="Sala com convite, participantes e controles"> | <img src="docs/screenshots/join.png" alt="Tela de entrar em sala"> |

<p align="center">
  <img src="docs/screenshots/about.png" alt="Configurações, página Sobre" width="800">
</p>

As imagens mostram a interface em inglês; ela também existe em português.

## Como funciona

1. O anfitrião clica em **Criar sala**, escolhe o que compartilhar (a tela inteira, só uma parte dela ou uma janela) e por qual rede. Normalmente é uma rede privada como Radmin VPN ou Tailscale; quem não tem pode entrar pela internet, se o anfitrião ligar isso na sala. O convite já vai para a área de transferência.
2. Os amigos colam o convite em **Entrar em sala**.
3. Dentro da sala, qualquer um pode compartilhar. As telas aparecem como cartões: dá para assistir uma, várias lado a lado ou todas. Cada tela tem o próprio volume.

Na primeira vez que você abre o Orbit, ele pergunta se pode criar uma regra no Firewall do Windows, para os amigos conseguirem entrar nas suas salas. O Windows pede confirmação uma vez só.

## O que ele faz

- Captura um monitor, só uma parte dele, uma janela ou um jogo pelo Windows Graphics Capture e codifica na placa de vídeo (NVENC, AMF ou Quick Sync) em AV1, HEVC ou H.264, o melhor que todos na sala conseguem tocar.
- Manda só o som dos aplicativos que você marcar. Apps de conversa como Discord e WhatsApp nunca entram, e se não der para isolar o som o Orbit avisa em vez de pegar mais.
- Se adapta à internet de cada um. Uma conexão fraca primeiro recebe menos bits na mesma resolução e depois uma versão mais leve, sem atrapalhar os outros.
- Três prioridades ao compartilhar: Equilibrado, Qualidade máxima (mantém a nitidez para texto e pixel art) e Fluidez (menor atraso).
- Criptografa tudo com TLS 1.3 sobre QUIC. O convite é curto (uns 48 caracteres) e carrega parte da impressão digital da chave do anfitrião, então ninguém consegue se passar pela sala. O anfitrião pode remover qualquer pessoa e trocar o convite.
- Se atualiza sozinho: ao abrir, o Orbit pergunta uma vez ao GitHub se há versão nova e só instala depois de conferir a assinatura dela. Dá para desligar nas configurações, e ele não fica procurando enquanto está aberto.
- Entrada pela internet opcional, sala por sala, para amigos sem VPN. O Orbit pede ao roteador uma porta aleatória só enquanto a sala está aberta, confere cada endereço antes de fazer qualquer coisa, e o anfitrião aprova cada pessoa que entra por ali. Vem desligada, e dá para esconder a opção.
- Zoom em qualquer tela que você assiste (Ctrl + roda do mouse, arraste para mover), só para você. Botão direito para apontar algo: quem está vendo, e quem compartilha, vê uma marca com o seu nome.
- Equilibra o volume entre as telas e lembra o volume de cada amigo.
- Convite fixo (opcional, só pela rede privada): o mesmo convite sempre, para deixar salvo no grupo.
- Janela flutuante, tela cheia, atalhos de teclado, temas, ícone na bandeja e interface em português ou inglês, seguindo o Windows (dá para trocar nas configurações).
- "Copiar relatório" nas configurações junta versões, placa de vídeo e o fim do registro para quem for te ajudar. Nada é enviado para lugar nenhum.

O que ele não faz: não burla DRM. Netflix, Disney+ e parecidos aparecem pretos em qualquer captura, e o Orbit avisa quando isso acontece.

## Compilando

Você precisa de Windows 10 ou 11, do [Rust](https://rustup.rs) estável e das ferramentas de compilação do MSVC.

```powershell
cargo build -p orbit-desktop --release
```

O programa sai em `target\release\orbit.exe`. Para gerar o zip e, com o [Inno Setup](https://jrsoftware.org/isinfo.php) instalado, o instalador:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

Mais detalhes em [docs/BUILD.md](docs/BUILD.md). A arquitetura está em [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), e as decisões de rede e segurança em [docs/NETWORK.md](docs/NETWORK.md) e [docs/SECURITY.md](docs/SECURITY.md).

## Contribuindo

Relatos de bug, ideias e pull requests são bem-vindos. Antes, dê uma lida no [CONTRIBUTING.md](CONTRIBUTING.md): ele explica o que cabe no projeto, como propor uma mudança e o que um PR precisa ter (prints ou um vídeo curto para qualquer coisa que dê para ver ou sentir). Toda mudança passa por revisão antes de entrar.

Problemas de segurança devem ser relatados em particular, como explica o [SECURITY.md](SECURITY.md).

## Licença

O Orbit é software livre sob a [GNU General Public License v3.0](LICENSE). Você pode usar, estudar, modificar e compartilhar; se distribuir uma versão modificada, o código dela precisa ficar disponível sob a mesma licença.

A interface é feita com [Slint](https://slint.dev), usado sob a licença Slint Royalty-free.

<a href="https://slint.dev"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg#gh-light-mode-only" height="60"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-dark.svg#gh-dark-mode-only" height="60"></a>
