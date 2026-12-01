# Novidades

[English](CHANGELOG.md)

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
