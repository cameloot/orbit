# Orbit — atualização de qualidade de vida e estabilidade

Esta revisão é cumulativa sobre a versão anterior (ver `ATUALIZACAO.md`). O projeto continua usando captura e codificação por hardware via Direct3D 11, Media Foundation e WASAPI. Não foi alterado o protocolo de rede nem o Cargo.lock.

## Experiência na sala

- Convidados que pressionam Esc na sala normal recebem a confirmação antes de sair, mesmo quando estão assistindo a telas. Esc fecha primeiro os painéis/modos de tela cheia ou compacto, como antes.
- Configurações > Aplicativo > Não perguntar ao sair da sala: desligado por padrão, persistido no arquivo de configurações. Quando ativado, o convidado sai sem confirmação. A confirmação de encerramento/transferência de sala do host permanece.
- Uma transmissão que não entrega o primeiro quadro pede novo keyframe em 3 segundos e reabre o decodificador após 10 segundos. Até duas tentativas automáticas adicionais; se não funcionar, a tela mostra um erro e botão Tentar novamente.
- Falhas explícitas de decodificador também provocam recuperação limitada. Eventos e quadros de instâncias anteriores não são aceitos pelo novo tile.

## Áudio compartilhado

- Configurações > Áudio > Selecionar áudio automaticamente: ligado por padrão. Também disponível na criação de sala e na configuração da transmissão.
- No Windows com suporte a process loopback: descoberta periódica de sessões de áudio de saída; aplicativos com som iniciados durante a transmissão passam a ser elegíveis. Limite de 16 raízes de processos, deduplicação de árvores e bloqueio de processos de comunicação conhecidos e Orbit. A seleção manual e desligar áudio continuam disponíveis.
- Ampliação da lista de processos de comunicação (Discord, variantes de TeamSpeak, clientes alternativos conhecidos, etc.) e checagem de ancestrais/descendentes reconhecidos. Sem captura do microfone.
- **Limitação:** processos desconhecidos, novos processos filhos entre verificações e chamadas em navegadores podem misturar áudio que não pode ser isolado. Em conversas sensíveis, desligue o áudio ou escolha explicitamente os aplicativos seguros. Em sistemas antigos sem process loopback, o modo legado captura o dispositivo de saída e bloqueia quando detecta programas de voz reconhecidos; não há isolamento por processo nesse modo.
- Falha de ativação de uma fonte recebe cooldown. Enumeração e ativação por aplicativo acontecem na thread de áudio e não na inicialização bloqueante da UI. Inicialização COM de listas balanceada.

## Vídeo, AMD, NVIDIA e Intel

- Ordem de candidatos de codificador: adaptador D3D11 correspondente primeiro; identificação de fabricante também pelo nome quando o driver não anuncia o ID.
- Tentativas de tipos de mídia alternativos, perfil padrão do driver quando o perfil explícito é rejeitado e seleção de outros tipos NV12 compatíveis.
- Inicialização em sequência: configuração pedida; H.264 na mesma qualidade; H.264 até 1080p30 / 12 Mbps; H.264 até 720p30 / 8 Mbps. Tentativas idênticas são omitidas, bitrate e resolução nunca aumentam. A qualidade efetiva é anunciada e mostrada; as preferências salvas permanecem as escolhidas.
- Falha durante a transmissão: até duas retomadas automáticas em modo de compatibilidade, com redução temporária de qualidade e proteção contra eventos de instâncias antigas. Reset de GPU invalida caches de capacidade/codificadores. Início tem timeout de 15 segundos; encerramento dos workers de vídeo tem espera limitada para não ficar eternamente preso ao driver.
- Watchdog também detecta codificador que não sinaliza disponibilidade de entrada, além daquele que deixa de entregar saída.
- Identificação de IDR/IRAP H.264/HEVC por NAL além do indicador do driver. Retenção dos conjuntos de parâmetros Annex B de vídeo e reinserção nos quadros-chave quando necessários.
- Quando qualidade leve não está pronta, quadros principais continuam disponíveis até um quadro-chave próprio da leve. Mudanças de codificador sinalizam descontinuidade para limpar referências antigas, evitando intercalar quadros de duas instâncias de codificador.
- Menor cadência de conversão sem espectadores do fluxo principal; encoder leve ocioso não recebe novos quadros; limite de entradas pendentes reduz risco de reutilizar superfícies enquanto ainda estão em uso. O protocolo de mídia não mudou.

## Testes e estado da validação

Regressões adicionadas para valores padrão / persistência, seleção automática/manual de áudio, exclusão de aplicativos e árvores, detecção de novas sessões, ordem de compatibilidade e NALs H.264/HEVC. São testes de código, não resultados de testes executados.

Neste ambiente Linux não há Rust/Cargo/rustfmt nem GPU Windows/Media Foundation/WASAPI disponíveis. As mudanças foram revisadas estaticamente e o ZIP verificado, mas **não foi possível compilar, executar testes Rust ou medir performance em hardware real**. A inicialização de drivers ainda é síncrona, limitada a 15 segundos; um driver travado pode manter um worker em segundo plano até retornar ou até o processo terminar.

### Verificação local (Windows)

Abra PowerShell na pasta do projeto, com Rust estável, componentes rustfmt/clippy e MSVC instalados:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\validate.ps1 -Format
```

Teste manual recomendado:
1. Convidado: Esc/cancelar, Esc/confirmar, botão sair; ativar e desativar preferência e reiniciar Orbit.
2. Host: abrir sala com participantes, cancelar, encerrar ou transferir conforme disponibilidade.
3. Windows 11 e Windows 10 compatível: compartilhar áudio sem marcar apps; abrir jogo/player depois de iniciar; validar Discord/TeamSpeak e Orbit fora do mix; testar seleção manual, áudio desativado e chamadas no navegador.
4. Testar AMD (AMF), NVIDIA (NVENC) e Intel (Quick Sync), inclusive GPUs híbridas, encoder automático e H.264, HEVC e AV1 quando suportados.
5. Compartilhar 720p/1080p, 30/60 FPS; entrar em tela estática, assistir várias telas, alternar destaque, minimizar/restaurar, trocar qualidade, interromper rede temporariamente.
6. Forçar falha de encoder/decoder ou reset de driver em ambiente controlado; observar recuperação limitada e botão de nova tentativa. Conferir que sair da sala durante a recuperação não inicia outra captura.
7. Comparar GPU Video Encode/Decode, renderização, CPU, RAM, FPS do jogo, latência e taxa real no mesmo PC antes/depois. Não presumir ganhos sem medição.

A revisão não é uma release oficial nem inclui um executável Windows compilado; recomenda-se validar antes de publicar para usuários.
