# Novidades

[English](CHANGELOG.md)

## 0.9.0 - 2026-12-04

O Open Explorer 0.9.0 mostra a prévia dos arquivos no Espaço, guarda pastas criptografadas em servidores e nuvens, roda tarefas agendadas mesmo com o aplicativo fechado e traz uma linha de comando no estilo do rclone.

### Prévia rápida

- O Espaço sobre um arquivo mostra ele por cima da janela, do seu computador, das nuvens e dos servidores. Os botões dela vão para o arquivo anterior e o próximo.
- As imagens abrem nos formatos de sempre e também em TIFF, AVIF e JPEG XL. No Windows, HEIC, RAW de câmera e imagens muito grandes aparecem pela miniatura do próprio Windows.
- Arquivos de texto, código e Markdown aparecem numa folha, e PDFs página por página. Texto em chinês, japonês e coreano num PDF que não traz as próprias fontes é desenhado com as fontes do sistema.

### Pastas criptografadas

- Nova pasta criptografada cria uma pasta cujos arquivos são criptografados neste computador antes de irem para um servidor ou nuvem. Com a senha, o painel mostra os arquivos como em qualquer pasta.
- Abrir como pasta criptografada abre uma criada pelo rclone, que usa o mesmo formato.
- A senha pode ficar guardada no cofre de credenciais deste computador, nunca num arquivo. Reconectar uma conta também reconecta as pastas criptografadas dela.

### Tarefas agendadas

- Tarefas agendadas copiam, movem ou sincronizam pastas uma vez num horário marcado, a cada tantos dias, semanas ou meses, ou cada vez que você entra no computador.
- As tarefas rodam mesmo com o Open Explorer fechado, no Windows (a cópia portátil também), no Linux e no macOS. Uma tarefa que não pôde rodar na hora dela aparece como Pulada.

### Linha de comando

- Uma linha de comando no estilo do rclone chega a todos os lugares que os painéis alcançam: listar, criar pastas, copiar, mover, sincronizar, comparar, excluir, mostrar o espaço usado e medir a velocidade, com `--dry-run` e `--json` onde fazem sentido.
- No Windows, o `openexplorer-cli` fica no PATH depois da instalação, e o `copy -P` mostra o andamento enquanto copia.

### Outras melhorias

- Renomear no Google Drive, OneDrive, Dropbox, MEGA e servidores aparece no painel conforme cada item é confirmado.
- O campo de endereço tem o menu do botão direito do próprio aplicativo: Recortar, Copiar, Colar, Colar e ir e Selecionar tudo, com ícones e atalhos.
- Um menu do botão direito abre na hora onde você clica, mesmo enquanto outro está fechando.
- A rolagem da roda do mouse começa na hora, sem arrancada lenta, em todas as janelas.
- Um clique na trilha da barra de rolagem de uma lista anda exatamente as linhas que estão à vista.
- Leitores de tela contam uma pasta da árvore entre as irmãs dela.
- Opções › Geral › Sobre lista as licenças de terceiros.

### Correções

- No modo Lista, em que os itens ficam em colunas da esquerda para a direita, a roda do mouse não fazia nada. Agora ela rola as colunas para o lado, como no Explorador do Windows.
- A sincronização podia perder um arquivo cujo nome muda só em maiúsculas e minúsculas entre os dois lados, como Docs\a.txt e docs\a.txt: ela achava que eram dois arquivos, copiava um e apagava o outro. Agora entende que são o mesmo arquivo.
- Uma cópia no computador interrompida no meio (a janela fechada, o aplicativo encerrado) podia deixar um arquivo incompleto com o nome verdadeiro. Arquivos grandes agora só recebem o nome quando estão inteiros.
- No Linux e no macOS, Cancelar esperava o arquivo que estava sendo copiado terminar, mesmo um arquivo de vários gigabytes. Agora para no meio do arquivo e apaga a parte copiada.
- No Linux e no macOS, um arquivo copiado ficava com a data de hoje, e uma sincronização logo depois copiava tudo de novo. Agora as cópias mantêm a data do original.
- No Linux, as contas de nuvem precisavam entrar de novo depois de cada reinício. Agora os logins ficam guardados no chaveiro do sistema (GNOME Keyring, KWallet).
- No Linux e no macOS, Transferências e as mensagens de cópia escreviam os caminhos com barra invertida, como "Servidor\arquivo.txt". Agora usam "/".
- Num caminho profundo numa janela estreita, a barra de endereço encolhia cada passo até sobrarem só as setas. Agora a pasta aberta mantém o nome.
- Com o tema claro num Windows configurado para apps escuros, alguns menus e dicas desenhados pelo Windows saíam escuros. Agora seguem o tema escolhido em Opções.

## 0.8.0 - 2026-12-01

O Open Explorer 0.8.0 dá um visual novo e único ao aplicativo inteiro, solta arquivos nas pastas da árvore e da lista, e continua de onde parou depois que o computador dorme.

### Antes de atualizar

- No Windows, se você está na 0.6.0 ou anterior e o seu nome de usuário tem letras como ã, é ou ç, a atualização automática falha. Baixe o instalador da 0.8.0 na página desta versão e execute-o uma vez; suas configurações e contas continuam.

### Visual novo

- Opções, Sincronizar e Adicionar conta são organizadas em cartões, com o mesmo visual em todo o aplicativo.
- Contas lista cada conta na largura toda, com uma linha de espaço usado mais curta e os botões aparecendo quando o ponteiro está sobre ela.
- As janelas de diálogo ficaram menores e do tamanho do que perguntam, como Nova pasta, Propriedades, Excluir, Compartilhar e a pergunta antes de sair.
- Os menus do botão direito e os outros menus do aplicativo têm o mesmo visual: brancos, mais arredondados, com uma borda leve.
- Transferências mostra o estado de cada item numa etiqueta colorida, com uma barra de resumo no topo e um botão de cancelar em cada linha.
- Sincronizar mostra o nome da sincronização e os botões num cabeçalho e as contagens em etiquetas, e o Filtro usa chaves de liga e desliga.
- Renomear em massa escolhe o modo num controle segmentado, e as Regras vêm em grupos com uma busca.

### Arrastar e soltar

- Solte arquivos sobre uma pasta da árvore ou da lista para colocá-los nela. A pasta fica destacada enquanto o arraste está sobre ela.
- Onde os itens não podem ir, o ponteiro vira o sinal vermelho de "não é possível soltar", e o aplicativo diz o motivo.
- No Windows, os itens do Google Drive, de nuvem e de servidor que você arrasta mostram os ponteiros de mover, copiar e não é possível soltar na janela inteira.
- A roda do mouse e as bordas da lista rolam a lista enquanto você arrasta.

### Google Drive

- Cada item que uma movimentação, cópia ou renomeação trata sai de um painel e aparece no outro assim que o Google confirma, também nos painéis abertos na mesma pasta.
- Arrastar ou recortar itens dos resultados da pesquisa agora move em vez de copiar.

### Pesquisa

- O campo de pesquisa tem um × que o esvazia e sai dos resultados, no seu computador, nos servidores e no Google Drive.
- No Google Drive, Enter com o campo de pesquisa vazio sai dos resultados e volta para onde a pesquisa começou.
- Numa pasta aberta a partir dos resultados da pesquisa do Google Drive, o campo vazio e Enter, Esc ou o × voltam primeiro para os resultados.

### Suspensão e retorno

- Depois que o computador volta da suspensão, o aplicativo espera a rede, conecta de novo aos servidores e ao Telegram, e as pastas de nuvem na tela se atualizam alguns segundos depois.
- Uma transferência interrompida pela suspensão roda de novo quando uma segunda tentativa é segura.
- Com a tela bloqueada, o Backblaze B2 e o Telegram param de procurar mudanças, como já fazem quando outra janela está na frente.

### Outras melhorias

- A partir desta versão, a janela de atualização mostra as novidades no idioma do aplicativo.
- A partir desta versão, as atualizações no Windows se instalam sem mostrar a janela do instalador. O Windows ainda pode pedir permissão de administrador.
- Arrastar o marcador da barra de rolagem move a lista no sentido do ponteiro, e a rolagem ficou mais leve.
- O cursor de texto pisca no ritmo do seu sistema.
- Enter aciona o botão em foco em todas as janelas.
- As setas do teclado passam de um cartão para outro em Adicionar conta.
- Os campos de nome param em 255 caracteres, o maior nome que o Windows aceita.
- Um tamanho sempre fica numa linha só.
- Quando o sistema desliga ou encerra a sua sessão, o aplicativo não começa nada novo enquanto fecha.

## 0.7.2 - 2026-11-30

O Open Explorer 0.7.2 move ou copia o que você arrasta entre os painéis conforme o destino, e copia entre duas contas do Google Drive.

### Antes de atualizar

- No Windows, se você está na 0.6.0 ou anterior e o seu nome de usuário tem letras como ã, é ou ç, a atualização automática falha. Baixe o instalador da 0.7.2 na página desta versão e execute-o uma vez; suas configurações e contas continuam.

### Arrastar e soltar

- Arrastar entre painéis move dentro de um mesmo lugar e copia entre lugares diferentes. Um lugar é um disco do seu computador, uma conta de nuvem ou um servidor.
- Os arquivos do seu computador funcionam como antes: no mesmo disco, move; para outro disco ou uma nuvem, copia.
- No Windows, os itens arrastados de um painel do Google Drive, de nuvem ou de servidor agora são movidos dentro da mesma conta. Antes, eram sempre copiados.
- Entre duas contas do Google Drive, arrastar move quando uma delas pode mover itens nas duas pastas, como um drive compartilhado em que as duas contas estão. Senão, copia, e o original fica onde estava.
- Segure Ctrl para copiar em vez de mover.
- Os itens arrastados de um painel do Google Drive, de nuvem ou de servidor caem no painel sob o ponteiro, com um, dois ou quatro painéis, e também sobre as abas dele.

### Google Drive entre contas

- Copiar e Colar, Recortar e Colar e as setas entre os painéis agora funcionam entre duas contas do Google Drive.
- Quando uma das contas alcança as duas pastas, o próprio Google copia ou move os itens, sem baixá-los.
- Senão, o aplicativo baixa os itens de uma conta e os envia para a outra.
- Documentos, Planilhas e Apresentações Google copiados assim chegam como arquivos do Word, Excel e PowerPoint, e Recortar deixa os originais onde estão.
- Itens de várias contas colados numa mesma pasta vão uma conta depois da outra, então um nome já usado é perguntado em vez de aparecer duas vezes.

### Correções

- Copiar resultados da pesquisa de várias contas do Google Drive para um servidor não deixa mais um arquivo sobrescrever outro de mesmo nome.
