# Orbit 0.25.0 — atualização de código-fonte

Objetivo: qualidade de imagem, simplicidade e baixo impacto enquanto joga.
A base é o pacote de QoL/estabilidade da 0.24.0; não há histórico de salas recentes.

## O que mudou

- Confirmação de saída por padrão: ESC também pede confirmação; a opção de pular confirmação é opt-in.
- Compartilhamento com áudio automático, mixer por aplicativo, exclusões persistentes, rejeição de aplicativos de voz reconhecidos e ajuste de volume enviado. Limitações: dependência do process loopback no Windows; apps de voz no navegador podem compartilhar o mesmo processo que outros sons; áudio de endpoint legado não permite o mixer individual.
- Pausa física do envio de áudio/vídeo, retomada com a última escolha, acesso direto à troca da fonte e ajustes na sala. Troca e retomada podem causar uma breve interrupção.
- GPU: modo adaptativo com redução/restauração gradual de FPS em sobrecarga local, leve (até 30 FPS), equilibrado (até 60 FPS), qualidade (taxa solicitada). O bitrate/resolução permanecem regidos pelas configurações e adaptação de rede já existente. Redução de miniaturas: menor resolução durante o compartilhamento e limite de 12 capturas prioritárias por atualização.
- Perfis personalizados nos slots Jogos, Cinema e Texto. Novo 120 FPS, sujeito à GPU, origem e conexão. Buffer ultrabaixo opcional, normal e cinema (buffer local estável; não sincroniza espectadores).
- Evita eventos antigos de reconexões, reinicializa estado de reprodução após recuperar a sessão, solicita novos quadros-chave e evita diagnósticos falsos enquanto reconecta. Não garante recuperação de todo defeito do driver.
- Indicador de espectadores (contagem no host, presença/ausência no convidado), status ao vivo e aviso de novo compartilhamento com o app minimizado; não há injeção de overlay em jogos.
- Distrito Neon (amarelo industrial e interface original, sem arte/símbolos de terceiros), Floresta, Grafite e Ártico. Disponíveis nas configurações e menu de temas da sala.
- Favoritos opcionais, inseridos/removidos exclusivamente pelo usuário, armazenados com DPAPI; convites temporários podem expirar. Nenhum histórico de salas.
- Aviso de privacidade para captura de tela inteira. Use captura de janela ou o Não incomodar do Windows; não se promete bloquear todas as notificações de terceiros.
- Sem novas dependências externas; preserva a cadeia de distribuição, autoatualização e assinatura.

## Pesquisa técnica e decisões

- Microsoft Media Foundation, CODECAPI_AVEncCommonQualityVsSpeed: ajuste de qualidade/desempenho do codificador; respeita suporte real do MFT/driver.
  https://learn.microsoft.com/en-us/windows/win32/medfound/codecapi-avenccommonqualityvsspeed
- Microsoft Windows Graphics Capture: captura HDR exige formato e tratamento de cor ao longo de todo pipeline; não anunciar HDR sem implementação/testes completos.
  https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture
- AMD AMF e NVIDIA Video Codec SDK: qualidade, latência e desempenho dependem da geração e configuração; aqui são usados os encoders Media Foundation por hardware, não integração nativa AMF/NVENC.
  https://github.com/GPUOpen-LibrariesAndSDKs/AMF
  https://developer.nvidia.com/video-codec-sdk

## Validação antes de publicar

Esta entrega contém código, não binários. O ambiente de edição não dispõe de
Rust/Cargo e de Windows/D3D11/GPUs reais. A revisão estática e integridade ZIP
não substituem compilação, clippy, testes ou medições. Não publique se a validação falhar.

Em Windows, com MSVC e Rust instalados, execute:
`powershell -ExecutionPolicy Bypass -File scripts\validate.ps1 -Format`.

Teste manual: duas máquinas, host e convidado, ESC em ambas as preferências, vídeo/áudio
automático e manual, Discord/TS, ganho/exclusão, pause/resume, tela/janela, temas
na sala/configurações, favoritos e expiração; 30/60/120 FPS e quatro modos GPU;
GPU NVIDIA, AMD e Intel, sistema com iGPU+dGPU; reconectar, driver reset,
trocar fonte, falha de codificador, perda de pacotes, jogo fullscreen
e instalador/atualização sobre 0.24.0. Compare CPU/GPU/RAM/frametime,
FPS capturado/codificado e latência antes/depois usando o modo desenvolvedor já existente.

## Publicação

Extraia o ZIP de fonte em uma pasta temporária única; mantenha a subpasta orbit.
No checkout Git limpo da 0.24.0 execute o script do arquivo extraído:
`& "<pasta>\orbit\scripts\update-github.ps1" -SourceRoot "<pasta>\orbit"`.
Ele copia sem apagar arquivos e sem copiar .git, target, dist ou update-key.txt,
roda format/clippy/test/build e mostra o diff. Após testar e revisar:

```powershell
git add -A
git commit -m "0.25.0: quality, performance, themes and usability"
git push
# depois que o CI ficar verde
git tag -a v0.25.0 -m "Orbit 0.25.0"
git push origin v0.25.0
```

O workflow Release usa Windows e Inno Setup, mantém a chave ORBIT_UPDATE_KEY
no ambiente release, gera o instalador, o ZIP portátil, o SHA-256 e o manifesto
de atualização. A release é um rascunho: aprove a execução quando necessário,
revise os assets e publique quando os testes reais passarem. Não troque a chave
nem o identificador do instalador.
