# Orbit — revisão de código e QoL

## Sobre esta edição

Esta é uma cópia modificada do código-fonte fornecido, baseado na versão 0.24.0.
Não é uma release oficial, não contém um executável compilado nem um instalador
assinado. O código original e os créditos continuam sob a licença GPL-3.0.

Mantivemos a versão e o formato do protocolo (12), os codecs, a arquitetura
Rust/Slint, o formato dos convites, a assinatura das atualizações e as
dependências fixadas no Cargo.lock. Não foi iniciada nenhuma publicação.
A compatibilidade binária e a interoperabilidade com a versão original
precisam ser testadas em Windows.

## Principais alterações

### Transmissão e rede
- Recepção de vídeo com até 32 tarefas simultâneas por conexão e encerramento
  das tarefas ao desconectar.
- Timeout de 10 segundos para leituras de quadros incompletos.
- Filas de entrada menores (64 mensagens no espectador e 32 no upload ao
  anfitrião) e limite de 24 MiB por fila de reordenação.
- Controle de quadros duplicados, descontinuidades, épocas e sequências.
  Uma falha de uma época anterior não remove a leitura da época atual.
- Reinício do tempo de espera quando a sequência progride; novas tentativas
  de solicitar um quadro-chave quando não há um disponível.
- Descarte do restante do lote se o decodificador não aceitar um quadro.
- Validação de tamanho, timestamps, sequência e formato de áudio nas
  mensagens. Limites das dimensões e bitrate são aplicados também às
  informações recebidas pelo espectador.
- Uploads de conexões substituídas são ignorados. Encerramento da conexão
  quando a via de controle termina inesperadamente, evitando sessões
  órfãs. O controle de taxa de pedidos de quadros-chave é mantido.
- Limite de 32 MiB para quadros comprimidos pendentes no decodificador,
  descarte da fila danificada e recuperação por quadro-chave.

Os limites acima são **por fila/conexão**, não um teto para toda a memória
do processo; os números são escolhas conservadoras iniciais e devem ser
ajustados apenas após medições reais (inclusive com 4–6 telas e bitrates altos).

### Áudio e vídeo
- O relógio de vídeo respeita a âncora futura, permitindo que o atraso de
  reprodução configurado realmente tenha efeito.
- Cálculos de timestamps protegidos contra estouro de inteiros.
- Perdas longas de áudio reinicializam o buffer, em vez de reproduzir PCM
  sobre uma linha do tempo antiga. Captura evita rajadas de áudio atrasado
  após suspensão.
- Mixer não acessa além de pacotes truncados, limita entradas grandes e
  remove amostras NaN/infinitas.
- Quadros-chave de recuperação limpam o estado do decodificador preservando
  o relógio do áudio quando a época não mudou.

### Preferências e estabilidade
- Limites de leitura e gravação da configuração são consistentes.
- Preferências cosméticas inválidas e volumes individuais inválidos são
  tratados sem descartar as outras configurações válidas.
- A pasta de configuração anterior à mudança de nome não é apagada se a
  migração falhar ou se já existir uma pasta nova.
- O estado das atualizações evita verificações e downloads concorrentes,
  permite procurar uma versão novamente depois de dispensá-la e trata falhas
  de criação da thread. A verificação da assinatura continua intacta.

### Interface
- Tela inicial e tela de entrada podem rolar caso o conteúdo não caiba,
  especialmente ao usar zoom de interface, banners e janelas menores.
- Cancelamento visível da conexão em andamento, inclusive com Esc;
  campos não são editáveis durante uma tentativa.
- Botões de texto recebem rótulos semânticos; campos desabilitados não
  respondem a cliques.
- Melhor contraste de textos secundários nos temas existentes e de textos
  sobre botões de destaque (inclusive cores personalizadas).

### Qualidade
- Testes unitários de regressão foram acrescentados para reordenação,
  relógio, mixer, protocolo/áudio, configurações e contraste.
- O workflow do GitHub Actions passa a executar testes com dependências
  travadas no Cargo.lock antes de gerar o build.
- Adicionado um script de validação local.

## Como validar e compilar no Windows

Instale os pré-requisitos indicados no README (Rust, MSVC, suporte a DirectX);
abra o PowerShell na raiz desta cópia depois de extrair o ZIP:

    powershell -ExecutionPolicy Bypass -File scripts\validate.ps1 -Format

O parâmetro -Format executa rustfmt antes da checagem. Sem ele, o script
verifica formatação, Clippy, testes e o build de release. O parâmetro
-SkipRelease deixa o build de release de fora.

Para compilar diretamente:

    cargo build -p orbit-desktop --release --locked

Se a compilação passar, o executável estará em target\release\orbit.exe.

### Checklist de aceitação manual
1. Criar uma sala em rede privada e entrar com dois PCs.
2. Interromper a rede temporariamente, recuperar e verificar que uma
   retransmissão antiga não reaparece após reiniciar a transmissão.
3. Testar 720p, 1080p e resolução nativa; H.264, HEVC e AV1 quando disponíveis;
   alternar qualidade, grid, janela flutuante e tela cheia.
4. Capturar apenas aplicativos selecionados; testar áudio silenciado,
   perda de pacotes e retorno após suspensão/hibernação. Confirmar que
   aplicativos de comunicação continuam excluídos.
5. Observar memória, CPU, GPU, latência e quadros perdidos em uma sala
   com vários compartilhamentos e conexão congestionada. Comparar com
   a versão anterior, ajustando os limites somente se necessário.
6. Testar português e inglês, todos os temas, zoom 90–125%, janelas
   pequenas, navegação por teclado e cancelamento da entrada.
7. Testar dispensar e procurar uma atualização novamente, incluindo falha
   de conexão, sem instalar uma release durante a revisão.
8. Testar a configuração corrompida, a migração de ProjectOrbit para Orbit
   e a persistência dos volumes.

## Estado da verificação

O ambiente de edição é Linux, sem rustc, Cargo ou rustfmt instalados e
sem APIs Windows/Direct3D/WASAPI. Não foi possível compilar, renderizar
Slint, executar os testes Rust ou medir desempenho real aqui. A revisão
foi estática: verificação de referências e alterações, cálculo independente
de contraste dos temas, leitura dos manifests e integridade do ZIP.
Execute o script acima no Windows antes de usar ou distribuir esta edição.
