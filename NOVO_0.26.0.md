# Orbit 0.26.0 — Orbit Connect

Atualização incremental com a base de 0.25.0 e as três correções da compilação
Windows conhecidas (separador de argumentos do PowerShell 5.1, loop Slint
no indicador ao vivo, captura de generation por valor no callback).

## Como usar

1. Na primeira abertura, a apresentação colorida de Orbit Connect é pulável.
   Abra Configurações › Orbit Connect › ID para configurar; o recurso vem desativado.
2. Escolha uma LAN privada ou uma VPN compatível, exatamente a rede em que
   a outra pessoa também estará. Copie o código completo de contato.
3. Troquem os códigos por um meio confiável e cadastrem um ao outro.
   O ID curto é só uma referência visual; não é suficiente para autenticar.
4. Ativem Convites diretos. Crie uma sala na mesma rede e pressione
   Convidar contatos, abaixo de Copiar convite.
5. O Orbit consulta os contatos importados; o destinatário deve estar com a
   janela aberta e disponível, e aceitar o convite recebido em até 60 s.

A descoberta é direcionada aos endereços privados contidos nos códigos, não
é um serviço global nem uma varredura da rede. Se o IPv4 mudar, recopie o
código e salve o mesmo contato pelo novo endereço. A impressão digital
criptográfica (e o ID curto) continua a mesma. A porta UDP 47896 é exclusiva
do Connect; não há mapeamento no roteador. Use uma rede com prefixo IPv4
on-link de /8 a /31, LAN RFC1918 ou VPN reconhecida. VPNs com /32 ou
isolamento entre pares podem não funcionar. A regra existente do Firewall
do Windows pode permitir o aplicativo; não abra essa porta na internet.

## Segurança

- Desativado por padrão; usuário escolhe a rede explicitamente.
- Identidade persistente independente da sala; certificado ECDSA P-256 e
  pin SHA-256 completo. TLS 1.3 mútuo/quinn/rustls, sem resumption ou 0-RTT,
  usando a pilha existente. Não confiamos em nickname, IP ou ID curto.
- Listener com endereço IPv4 vinculado, prefixo e lista de endereços
  autorizados; verificação do par endereço/certificado. Não usa DNS,
  mDNS público, multicast, broadcast ou varreduras de rede.
- Retry para verificar origem, até quatro handshakes simultâneos, limite de
  conexões pendentes, byte de operação e mensagens limitadas a 257 bytes;
  limite por IP e por contato, timeout de 3 segundos.
- DPAPI protege identidade e contatos locais; não protege o sistema contra
  malware que já executa com as credenciais do usuário.
- Aceitação manual. Prompt pendente vence em 60 segundos; apenas um convite
  por vez. Nunca compartilha tela ou executa comandos remotamente.
- O convite é o mesmo mecanismo de sala já existente, restrito ao endereço
  privado do remetente. O token normal da sala continua reutilizável até a
  expiração/rotação; a entrega direta e o aceite são de uso único na UI,
  não uma nova credencial individual de sala. Não alteramos o protocolo de
  mídia nem o processo de assinatura do atualizador.
- Ao remover contato, parar recurso, mudar rede ou fechar janela (inclusive
  para a bandeja), encerra listener e cancela pesquisas. Não há serviço
  separado, presença periódica nem conexão mantida indefinidamente.
- Discovery acontece somente no painel do host, em lotes de quatro
  contatos, e o outro Orbit só responde se estiver aberto e disponível.
  Conexões de mídia e ajustes de GPU não foram alterados.

## UI

- Menu inicial inspirado na referência: cartões compactos horizontais, botão
  separado de ajuste abre Criar sala com os últimos parâmetros/fonte
  disponíveis, sem iniciar a transmissão; ícones de diagnóstico, aparência
  e configurações. Preserva o menu central original.
- Apresentação pulável na primeira abertura após a atualização, com logos
  em várias cores e tamanhos, órbitas independentes e satélites com
  velocidades e direções diferentes. Um único relógio visual do Slint
  alimenta os movimentos, apenas enquanto a apresentação está visível.
  Respeita a preferência de redução de movimento e pode ser pausada.
- Configurações: Orbit Connect no topo, separado em ID e Contatos; grupos
  de vídeo/áudio e demais opções; Diagnóstico e Sobre no final. A lista
  lateral rola independentemente em janelas pequenas.
- ID e IDs dos contatos ocultos por padrão. Revelação visual pontual; ao
  sair da página, a revelação é descartada. O código completo próprio é
  gerado apenas ao copiá-lo. O formulário de contato é mascarado, com
  botão de colar, editar e confirmação para remover. Editar endereço
  exige que a identidade autenticada continue a mesma.
- Trocar abas de configuração não reinicia o listener do Connect; alterar
  apenas o nome de um contato também não. Descoberta manual permanece.
- ESC tem um tratamento de reserva no foco da janela e prioridade para
  fechar diálogos, ajustes da transmissão e sair de tela cheia ou janela
  compacta antes da saída da sala. Repetições de tecla são ignoradas;
  fechar diálogos restaura o foco. A confirmação padrão dos convidados
  permanece, respeitando a preferência explícita de não perguntar.
- Ao transmitir sozinho, a sala agora identifica a transmissão própria em
  vez de afirmar que ninguém está compartilhando.
- Não há lista de amigos na home, histórico de salas, chat, conta ou servidor.

## Limites e validação obrigatória

Este projeto foi revisado estaticamente; o ambiente de edição não dispõe de
Cargo/Rust, runtime Windows ou GPUs. Os testes adicionados de código de
contato, pinning, handshake TLS mútuo, escopo privado, armazenamento e filtro
de endereço foram escritos, mas não executados aqui. Também não houve
benchmark nem auditoria independente. Não publique se a validação falhar.

Em duas máquinas Windows:
- Teste a descoberta com Radmin, LAN local sem internet, VPN compatível,
  firewall bloqueado, redes diferentes, IP alterado e contato não recíproco.
- Verifique que um ID curto ou código de outro certificado não autentica;
  remova um contato e confirme que ele não consegue mais enviar convites.
- Aceite/recuse, teste expiração, repetição e mensagens inválidas; tente
  convidar enquanto a outra pessoa já está em sala.
- Teste fechar o painel durante a busca, janela na bandeja, iniciar em bandeja,
  reabrir janela, desligar recurso, trocar rede, desconectar VPN, identidade
  protegida corrompida e porta ocupada.
- Controle consumo em idle, janela fechada, e durante captura: CPU, memória,
  GPU, frametime, FPS e upload. Não há promessas de impacto zero sem medir.
- Teste tamanhos de janela, idiomas, todos os temas, atalhos da home,
  apresentação (movimentos independentes, pausar e desativar animações) e
  regressões do compartilhamento 0.25.0.
- Configurações: IDs ocultos em cada abertura; olho mostra somente o ID
  escolhido. O botão de copiar fornece o código completo; colar texto
  inválido mostra erro. Editar nome/endereço do mesmo ID funciona; um
  código de outra identidade é rejeitado. Remover exige confirmação.
- Sala convidado: clique no volume, controles, barra lateral e prévia;
  ESC abre confirmação; cancelar com ESC e pressionar ESC novamente
  abre a confirmação. Segurar ESC não deve fechar a confirmação sozinho.
  Teste também tela cheia, janela compacta, ajuda e painel de convites;
  o primeiro ESC deve fechar a camada aberta. Confira o comportamento com
  "não perguntar ao sair" ativo e desativado. No host, ESC primeiro para
  de assistir às telas no palco, como antes.
- Teste salas com 0.25.x e anteriores; o protocolo de sala não mudou, mas
  compatibilidade não foi verificada em hardware real.

### Referências técnicas
- RFC 9001, TLS sobre QUIC: https://www.rfc-editor.org/rfc/rfc9001
- rustls ClientCertVerifier: https://docs.rs/rustls/latest/rustls/server/danger/trait.ClientCertVerifier.html
- Quinn peer identity: https://docs.rs/quinn/latest/quinn/struct.Connection.html
- Microsoft DPAPI: https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata

## Atualização GitHub
A partir do checkout 0.25.0 limpo, extraia o ZIP de código-fonte em uma pasta
temporária única e execute o script update-github.ps1 da subpasta orbit.
Ele preserva .git, target, dist e update-key.txt; roda fmt, clippy, testes e
build. PowerShell 5.1 é suportado pelo script de validação corrigido.
Se a primeira edição 0.26.0 já tiver sido importada, use
`scripts\apply-refinement.ps1` desta edição com `-SourceRoot` apontando
à pasta orbit extraída. Ele copia somente os arquivos alterados nesta
revisão, faz backup temporário e pede confirmação se encontrou diferenças
locais nos arquivos afetados. Não reescreve tags publicadas.
Não publica automaticamente. Após a validação e os testes reais:
```powershell
git add -A
git commit -m "0.26.0: Orbit Connect, private invitations and home UI"
git push
# Após CI aprovado:
git tag -a v0.26.0 -m "Orbit 0.26.0"
git push origin v0.26.0
```
O workflow continua gerando setup, portátil e manifesto assinado na release
rascunho; não substitua a chave de atualização nem o ID do instalador.
