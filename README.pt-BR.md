<div align="center">

<img src="crates/app/assets/icon.png" alt="" height="96">

# Open Explorer

[![Versão mais recente](https://img.shields.io/github/v/release/orezraey/OpenExplorer?style=flat-square&label=Vers%C3%A3o)](https://github.com/orezraey/OpenExplorer/releases/latest)
![Windows, Linux, macOS](https://img.shields.io/badge/Plataformas-Windows%20%7C%20Linux%20%7C%20macOS-0078d4?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-b7410e?style=flat-square&logo=rust&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue?style=flat-square)](LICENSE)

Gerenciador de arquivos de até quatro painéis, com Google Drive, OneDrive, Dropbox, MEGA,
Backblaze B2, armazenamento compatível com S3, Telegram, Seafile, SFTP, SMB, FTP e WebDAV
integrados. Escrito em Rust.

[Recursos](#recursos) • [Instalação](#instalação) • [Velocidade](#velocidade-contra-o-air-explorer) • [Adicionar contas](#adicionar-contas) • [Linha de comando](#linha-de-comando) • [Compilar](#compilar) • [Licença](#licença)

[English](README.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-pt-dark.png">
  <img src="docs/screenshots/main-pt-light.png" alt="O Open Explorer com uma pasta de projeto do computador à esquerda, o mesmo projeto no Google Drive à direita, e envios em andamento na fila de transferências." width="880">
</picture>

</div>

O Open Explorer mostra o seu computador e as suas contas na nuvem lado a lado, e copia e move
arquivos entre qualquer um deles. Ele venceu o Air Explorer 6.0 em todas as 37 medições de uma
comparação automática, com mediana de 4,8 vezes menos tempo, e abre em 0,17 s.

## Recursos

- Um, dois ou quatro painéis, cada um com suas abas, árvore de pastas e histórico. Cada painel
  mostra os arquivos em Ícones extra grandes, Ícones grandes, Ícones médios, Lista ou Detalhes.
- Espaço livre num relance: o grupo Unidades da árvore mostra uma barra sob cada disco, e cada
  conta do Google Drive, OneDrive, Dropbox e MEGA com cota uma barra dela. Este Computador mostra os discos como o Explorador de
  Arquivos do Windows, com as nuvens que você escolher ao lado.
- Quantas contas você quiser em cada nuvem: Google Drive (drives compartilhados, com estrela,
  compartilhamento, lixeira), OneDrive (pessoal, corporativa e de estudante), Dropbox (pessoal e
  de equipe), MEGA (com login em duas etapas e links públicos), Backblaze B2, armazenamento
  compatível com S3 (Amazon S3, Wasabi, iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible
  Engine e endpoints customizados), Telegram e Seafile (API REST v2/v2.1 nativa, login em duas
  etapas e bibliotecas criptografadas).
- SFTP, FTP e FTPS, WebDAV, Nextcloud e ownCloud.
- Pastas compartilhadas de um NAS ou de um computador com Windows (SMB), também no Linux e no
  macOS.
- Treze nuvens WebDAV já vêm prontas para adicionar, e você digita só o seu login: Koofr, pCloud
  (EUA e UE), Yandex Disk, Mail.ru Cloud, MagentaCLOUD, HiDrive (STRATO e IONOS), kDrive, Stack,
  InfiniCLOUD, Mail.com Cloud e Onlime limeDRIVE. O formulário diz qual senha usar: vários pedem
  uma senha de app criada no site deles.
- Copiar e mover entre quaisquer dois lugares, com fila de transferências. Você escolhe quantos
  arquivos vão ao mesmo tempo, de 1 a 10. Quando o nome já existe no destino, o Open Explorer
  pergunta se deve substituir, pular, manter os dois ou copiar só os arquivos mais recentes.
  Pastas que já existem são juntadas.
- Pesquisa instantânea por nome nos discos NTFS locais, parecida com o Everything. A pesquisa no
  Google Drive vale para uma pasta, uma conta inteira ou todas as contas de uma vez; também dá
  para pesquisar no MEGA e nos servidores.
- As pastas abertas do Google Drive, OneDrive, Dropbox, MEGA e Seafile se atualizam quando os
  arquivos mudam em outro lugar.
- Desfazer e refazer renomear, mover, excluir e copiar.
- Arrastar e soltar de e para o Explorer do Windows.
- Atualiza sozinho pelo GitHub. Cada versão é assinada, e o Open Explorer confere a assinatura
  antes de instalar.
- Inglês e português.

Quando o nome já existe no destino:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/conflict-pt-dark.png">
  <img src="docs/screenshots/conflict-pt-light.png" alt="A janela que pergunta o que fazer quando já existe um arquivo com o mesmo nome no destino: substituir, pular, manter os dois ou copiar só os mais recentes." width="640">
</picture>

Uma pesquisa em todas as contas do Google de uma vez:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/search-pt-dark.png">
  <img src="docs/screenshots/search-pt-light.png" alt="Uma pesquisa no Google Drive em todas as contas, com a conta e a pasta de cada resultado na coluna Local." width="640">
</picture>

## Instalação

Baixe a versão mais recente em [Releases](https://github.com/orezraey/OpenExplorer/releases/latest):

| Arquivo | O que é |
| --- | --- |
| `OpenExplorer-<versão>-windows-x64-setup.exe` | Instalador para Windows, com atalho no menu Iniciar e desinstalador |
| `OpenExplorer-<versão>-windows-x64-portable.exe` | Windows, roda sem instalar |
| `OpenExplorer-<versão>-linux-x64.tar.gz` | Linux |
| `OpenExplorer-<versão>-macos-universal.zip` | macOS, Intel e Apple silicon |

> [!WARNING]
> Os arquivos para Windows ainda não têm assinatura de código, então o SmartScreen avisa na
> primeira vez. As versões para Linux e macOS são experimentais, e o macOS não tem a pesquisa
> local.

A primeira pesquisa local oferece instalar o serviço de pesquisa, o que pede permissão de
administrador uma vez. Para remover, rode como administrador:

```
"%ProgramFiles%\OpenExplorer\openexplorer-index.exe" index uninstall
```

## Velocidade contra o Air Explorer

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/speed-pt-dark.svg">
  <img src="docs/bench/speed-pt-light.svg" alt="Tempo para terminar nove tarefas, Open Explorer contra Air Explorer: de 1,1 a 25 vezes mais rápido." width="880">
</picture>

Medido em 25 e 26 de novembro de 2026, em um PC com Windows 11 e uma conexão de cerca de
1 Gbit/s, contra a versão gratuita do Air Explorer 6.0.0. Os dois apps moviam 2 arquivos por
vez, o limite da versão gratuita. O [`bench/compare.ps1`](bench/compare.ps1) controla os dois
apps pela Automação da Interface do Windows, como um leitor de tela faria, então nenhum dos dois
foi alterado e qualquer pessoa pode repetir o teste. Cada número é a mediana de várias
execuções. Os downloads foram medidos em pares alternados, porque a velocidade da conexão muda de
um minuto para outro. O resultado mais apertado, um download de 500 MiB do Dropbox, venceu 4 de
5 rodadas alternadas.

O tempo do Open Explorer em negrito, depois o do Air Explorer:

| | Google Drive | OneDrive | Dropbox | MEGA |
| --- | --- | --- | --- | --- |
| Abrir uma pasta de 5.000 arquivos, primeira vez | **4,7 s** · 20,3 s | **6,6 s** · 37,3 s | **2,7 s** · 6,0 s | **0,03 s** · 0,18 s |
| Abrir uma pasta de 1.000 pastas, primeira vez | **1,1 s** · 4,0 s | **0,03 s** · 12,1 s | **0,55 s** · 1,17 s | **0,03 s** · 0,17 s |
| Baixar um arquivo de 500 MiB | **6,1 s** · 8,3 s | **16,2 s** · 80,2 s | **7,9 s** · 8,5 s | **9,9 s** · 20,2 s |
| Baixar 100 pastas | **0,47 s** · 2,3 s | **0,09 s** · 2,3 s | **0,10 s** · 2,4 s | **0,10 s** · 2,4 s |
| Enviar um arquivo de 100 MiB | **4,6 s** · 7,3 s | **7,5 s** · 12,8 s | **3,0 s** · 4,9 s | **4,9 s** · 11,0 s |
| Enviar 100 arquivos de 512 KiB | **79 s** · 109 s | **44 s** · 87 s | **6,0 s** · 41 s | **66 s** · 108 s |

| | Open Explorer | Air Explorer 6.0 (gratuito) |
| --- | --- | --- |
| Abrir | **0,17 s** | 3,1 s |
| Memória, parado | **189 MB** | 240 MB |
| Abrir `C:\Windows\System32` (5.040 itens) | **0,03 s** | 0,21 s |
| Abrir `C:\Windows\WinSxS` (28.491 itens) | **0,16 s** | 1,09 s |
| Abrir de novo uma pasta na nuvem com 5.000 arquivos | **0,03 a 0,06 s** | 0,16 a 0,17 s |
| Baixar um arquivo de 2 GiB do Google Drive | **19,9 s** | 33,1 s |
| Contas em cada nuvem | **Quantas quiser** | Uma |
| Arquivos movidos ao mesmo tempo | **Você escolhe, de 1 a 10** | 2 |

Cada medição, com o modo como foi feita, está em
[`bench/results/comparison.csv`](bench/results/comparison.csv). O
[`bench/README.md`](bench/README.md) explica como rodar a comparação.

## Adicionar contas

Toda conta começa em Adicionar conta. O MEGA, o Seafile e os servidores pedem só os dados de
login. As nuvens abaixo pedem um passo no navegador ou uma chave.

### Google Drive

Adicionar conta → Google Drive → Conectar no navegador. O Google mostra o aviso "O Google não
verificou este app" até terminar de verificar o Open Explorer: clique em Avançado → Acessar Open
Explorer. Até lá, o Google também permite no máximo 100 usuários.

Para usar um cliente OAuth seu, ou ao compilar do código-fonte:

1. Crie um projeto no [console do Google Cloud](https://console.cloud.google.com) e ative a
   Google Drive API.
2. Configure a tela de permissão OAuth como Externo. No modo Teste, adicione sua conta como
   usuário de teste; o Google pede para entrar de novo a cada 7 dias.
3. Crie um ID do cliente OAuth do tipo App para computador e baixe o JSON.
4. No Open Explorer, vá em Adicionar conta → Google Drive → Alterar Client ID e cole o JSON.

Cada conta continua com o cliente com que entrou.

### OneDrive

Adicionar conta → OneDrive abre o login da Microsoft no navegador. Escolha a conta (pessoal,
corporativa ou de estudante) e permita que o Open Explorer acesse seus arquivos.

O Microsoft Graph não lista nem restaura a lixeira de uma conta corporativa ou de estudante,
então o Open Explorer a lê pela API REST do SharePoint. Abra a Lixeira da conta e clique em
Autorizar no navegador; algumas organizações exigem que um administrador conceda o
consentimento. Daí em diante a Lixeira lista o que foi excluído, de onde e quando, com
Restaurar, Excluir permanentemente e Esvaziar lixeira, e Desfazer traz de volta o que o Open
Explorer excluiu. Sem esse passo a conta funciona, mas sem a Lixeira. Contas pessoais não têm
Lixeira, porque o Graph não lista a delas, mas Desfazer restaura o que você excluir. O Cofre
Pessoal só abre no site ou no app da Microsoft.

<details>
<summary>Usar um registro de aplicativo seu</summary>

Registre um app no Microsoft Entra para "Contas em qualquer diretório organizacional e contas
pessoais da Microsoft", com a plataforma "Aplicativos móveis e da área de trabalho" e
`http://localhost`, fluxos de clientes públicos ligados, Graph `Files.ReadWrite.All`,
`offline_access` e `User.Read`, e SharePoint `AllSites.Write`. Depois salve `{"client_id": "…"}`
em `%APPDATA%\OpenExplorer\onedrive-client.json` ou defina `OPENEXPLORER_ONEDRIVE_CLIENT_ID`.

</details>

### Dropbox

Adicionar conta → Dropbox abre o login do Dropbox no navegador. Permita o Open Explorer lá.

<details>
<summary>Usar um app seu</summary>

Crie um app no Dropbox App Console com Scoped access e Full Dropbox, os escopos
`account_info.read`, `files.metadata.*`, `files.content.*` e `sharing.*`, e a URI de
redirecionamento `http://localhost:53719`. Depois salve `{"app_key": "…"}` em
`%APPDATA%\OpenExplorer\dropbox-client.json` ou defina `OPENEXPLORER_DROPBOX_APP_KEY`.

</details>

### Box

Crie um Custom App (OAuth 2.0 padrão) no [Box Developer Console](https://app.box.com/developers/console)
com a URI de redirecionamento `http://localhost:53721`. Informe o Client ID e o Client Secret em
Adicionar conta → Box e conclua o login no navegador, ou salve
`{"client_id": "…", "client_secret": "…"}` em `%APPDATA%\OpenExplorer\box-client.json`
(ou defina `OPENEXPLORER_BOX_CLIENT_ID` e `OPENEXPLORER_BOX_CLIENT_SECRET`).
Excluir move os itens para a Lixeira do Box, de onde podem ser restaurados ou excluídos permanentemente.

### Backblaze B2

Crie uma chave em Application Keys, no site da Backblaze. Ela pode valer para todos os buckets,
para um bucket ou para um prefixo. Ver e baixar pedem `listBuckets`, `listFiles` e `readFiles`.
Enviar, criar pastas, renomear e excluir pedem `writeFiles`, e Excluir todas as versões pede
`deleteFiles`. Depois vá em Adicionar conta → Backblaze B2 e digite o ID da chave e a chave de
aplicação, que o site mostra só uma vez.

### Armazenamento compatível com S3

Vá em Adicionar conta → Armazenamento compatível com S3 e escolha um provedor (Amazon S3, Wasabi,
iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible Engine ou endpoint customizado), depois
informe a região, o ID da chave de acesso e a chave secreta. Preencher o bucket opcional conecta
direto quando a chave não tem `s3:ListAllMyBuckets`. Listar, baixar, enviar e excluir usam
`s3:ListAllMyBuckets`, `s3:ListBucket`, `s3:GetObject`, `s3:PutObject` e `s3:DeleteObject`. A
chave secreta fica salva no cofre de credenciais do sistema.

> [!CAUTION]
> Excluir no armazenamento compatível com S3 é permanente, a menos que o bucket tenha
> versionamento ativado. Pela linha de comando, exclusões em `deletefile`, `purge` e `sync`
> exigem `--permanent`.

### Telegram

O Telegram guarda os seus arquivos num canal privado da sua própria conta. Cada pessoa registra
o próprio app do Telegram:

1. Entre em [my.telegram.org](https://my.telegram.org/apps) com o seu número e abra API
   development tools.
2. Crie um app com qualquer nome que não tenha a palavra Telegram, e a plataforma Desktop.
3. No Open Explorer, vá em Adicionar conta → Telegram, digite o api_id, o api_hash e o seu
   telefone, e depois o código que o Telegram mandar. Contas com verificação em duas etapas
   também pedem a senha.

As suas outras conversas aparecem ao lado do canal, só para leitura, como pastas de meses com os
arquivos enviados em cada um.

> [!CAUTION]
> Excluir no Telegram é permanente. Não há lixeira para restaurar.

### Seafile

Adicionar conta → Seafile conecta direto pela API REST nativa do Seafile (v2/v2.1) com o endereço
do servidor, e-mail (ou usuário) e senha, além do código de 6 dígitos quando a verificação em
duas etapas estiver ativa. Apenas o token de acesso da API fica salvo no cofre de credenciais do
sistema. Ao abrir uma biblioteca criptografada, o app pede a senha da biblioteca, que fica apenas
na memória e nunca é gravada no disco. Excluir envia os itens para a lixeira e o histórico da
biblioteca do Seafile.

## Linha de comando

O Open Explorer também funciona pela linha de comando, com os nomes de comando do rclone, para
scripts, agentes de IA ou para medir a velocidade de um download ou envio. Ele usa as contas e os
servidores já adicionados no app, não abre janela e não grava nada nas configurações nem no
histórico do app. Exemplos, com uma conta inventada:

```
openexplorer-cli listremotes --long
openexplorer-cli lsjson "gdrive-ana@example.com:Photos/2026"
openexplorer-cli mkdir "NAS:Backup/2026"
openexplorer-cli copy "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos" --transfers 4 -P
openexplorer-cli move "C:\Photos\2025" "gdrive-ana@example.com:Photos/2025" --dry-run
openexplorer-cli copy "C:\Videos" "NAS:Videos" --transfers 4 --json
openexplorer-cli check "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos"
openexplorer-cli sync "C:\Photos\2026" "dropbox-ana@example.com:Backup/Photos" --dry-run
openexplorer-cli speedtest "gdrive-ana@example.com:" --size 256M --files 4 --transfers 4
```

Isso é no Windows; no Linux e no macOS, digite `openexplorer` no lugar de `openexplorer-cli`.

Os comandos, que `openexplorer-cli <comando> --help` explica um a um:

- Contas: `version`, `listremotes [--long]`, `about <remoto:|caminho> [--json]`.
- Listar: `lsf <caminho> [--dirs-only|--files-only] [-R] [--max-depth N]`,
  `lsjson <caminho> [-R] [--max-depth N]`, `lsd <caminho> [-R] [--max-depth N]`,
  `ls <caminho> [--max-depth N]`, `lsl <caminho> [--max-depth N]`, `size <caminho> [--json]`.
- Comparar e medir: `check <origem> <destino> [--one-way]`,
  `speedtest <pasta> [--size 100M] [--files N] [--transfers N] [--json]`.
- Alterar: `mkdir <caminho>`, `touch <caminho...>`, `extract <arquivo> [destino] [--here]`,
  `compress <origem...> <destino.zip>`, `copy` e `copyto <origem> <destino> [--transfers N] [-u] [-v] [-P]
  [--json]`, `move` e `moveto <origem> <destino> [--transfers N] [-u] [-v] [-P] [--dry-run]
  [--json]`, `sync <origem> <destino> [--dry-run] [-u] [--permanent] [--json]`,
  `deletefile <arquivo> [--dry-run] [--permanent]`, `purge <pasta> [--dry-run] [--permanent]`.
- `help`.

Um caminho é um caminho local ou `<remoto>:<pastas>`, com as pastas como a barra de endereço
mostra. O `listremotes` mostra os nomes dos remotos:

- Google Drive, OneDrive, Dropbox e MEGA: `gdrive-`, `onedrive-`, `dropbox-` ou `mega-` e o
  e-mail da conta.
- Backblaze B2, armazenamento compatível com S3, Telegram e Seafile: `b2-`, `s3-`, `telegram-` ou
  `seafile-` e o nome da conta na árvore de pastas.
- Servidores FTP, SFTP, SMB e WebDAV: o nome deles no Open Explorer. Quando dois têm o mesmo nome,
  renomeie um.

O `lsf` e o `lsjson` listam uma pasta; o `-R` entra nas subpastas, e o `--max-depth N` para N
níveis abaixo (1 é só a pasta). O `lsd` lista pastas com as datas, o `ls` todos os arquivos
abaixo com o tamanho, o `lsl` o mesmo com as datas, e o `size` conta os arquivos e os bytes
abaixo de um caminho. As listagens, o `check` e o `sync` leem no máximo 64 níveis de pastas
abaixo; quando chegam lá, mostram um aviso e não leem mais fundo. O `about` mostra o espaço de uma
conta na nuvem: total, usado, livre e,
quando o serviço informa, na lixeira. Funciona no Google Drive, MEGA, Dropbox, OneDrive e Seafile,
e num caminho local mostra o disco onde ele está; nos outros lugares responde que não há suporte. O `check` compara duas pastas pela presença de cada
arquivo nos dois lados e pelo tamanho, não pela data, mostra cada diferença e termina com código
de saída 1 quando algo difere; o `--one-way` ignora arquivos que só existem no destino.

O `mkdir <caminho>` cria uma pasta (e as pastas pai que faltarem). O `touch <caminho...>` cria
um ou mais arquivos vazios em pastas existentes (em discos locais, no Google Drive e em servidores
conectados) e recusa se o destino já existir. O `extract <arquivo> [destino] [--here]` extrai
arquivos compactados locais usando o extrator configurado (HatchZip, 7-Zip, NanaZip, WinRAR,
PeaZip, Bandizip, executável personalizado ou a ferramenta nativa do sistema) para uma pasta com
o nome do arquivo ao lado dele, para `[destino]` ou para a própria pasta do arquivo com `--here`,
recusando caminhos inseguros e sobrescritas. O `compress <origem...> <destino.zip>` compacta
arquivos ou pastas locais em um novo `.zip` usando a ferramenta do sistema e recusa sobrescrever
um destino já existente.

O `copy` copia um arquivo, ou o que uma pasta contém, para a pasta de destino, e cria essa pasta
quando ela não existe. Arquivos que já estão no destino são pulados, como no `--ignore-existing`
do rclone. Com `-u` (`--update`), um arquivo substitui o do destino quando é pelo menos um
segundo mais novo, como o Substituir do app faz. O Google Drive guarda o que foi substituído:
como versão anterior quando é um envio, na lixeira dele quando a cópia é dentro da conta; nos
outros lugares, o PC incluído, o arquivo substituído é sobrescrito e não vai para lixeira. Sem
`-u`, o `copy` nunca exclui nem sobrescreve nada. No fim ele mostra os bytes movidos e a velocidade média, quantos itens
foram copiados, substituídos, pulados ou deram erro (contando o que está no topo da origem, uma
pasta uma vez só), o tempo gasto e quantas transferências correram ao mesmo tempo. O `--transfers` define quantos arquivos vão ao mesmo
tempo em envios e downloads, de 1 a 10 (sem ele, o número escolhido no app); o `-v` mostra uma
linha para cada item. O `-P` (`--progress`) mostra uma linha ao vivo enquanto copia: os bytes
feitos do total, a porcentagem, a velocidade do momento, o tempo restante quando ele é conhecido
e o tempo até ali. Num terminal a linha é redesenhada no lugar; quando a saída é capturada, vem
uma linha nova a cada segundo.

O `move` funciona como o `copy`, e cada item só sai da origem depois de chegar. Itens pulados
porque já existem no destino, ou, com `-u`, que não são mais novos que o de lá, ficam na origem.
O que sai do PC vai para a Lixeira, o que sai do Google Drive vai para a lixeira dele, e de
outros lugares sai como o Recortar do app faz: de servidores FTP, SFTP, SMB e WebDAV e do Telegram,
que não têm lixeira, cada item é excluído de vez assim que chega, como no rclone.

O `copyto` e o `moveto` copiam ou movem um arquivo ou pasta com outro nome: a última parte do
destino é o nome que ele recebe. Eles recusam quando esse nome já está em uso, ou quando a pasta
de destino já tem algo com o nome da origem; por isso o `copyto` não faz uma cópia com outro
nome na própria pasta da origem. O `moveto` dentro da mesma pasta é um renomear; um renomear
que só troca maiúsculas e minúsculas depende de o servidor aceitar.

O `deletefile` manda um arquivo, e o `purge` uma pasta com tudo o que ela tem, para a Lixeira ou
a lixeira do serviço. Onde excluir seria permanente (servidores FTP, SFTP, SMB e WebDAV, Telegram,
pastas de rede, a Lixeira do MEGA, e o PC quando "Não mover arquivos locais para a Lixeira" está
ligado no app) eles recusam, a não ser com `--permanent`, que ali exclui de vez e não tem volta.
Onde há lixeira, tudo vai para ela, com `--permanent` também. Eles sempre recusam a raiz de um
disco ou de uma conta, uma pasta dada ao `deletefile` e um arquivo dado ao `purge`. Com
`--dry-run`, o `move`, o `moveto`, o `deletefile` e o `purge` só mostram o que fariam, inclusive
uma exclusão permanente, e não mudam nada.

O `sync` deixa a pasta de destino idêntica à pasta de origem, em um só sentido, pelo próprio
mecanismo de Sincronizar do app no modo Espelho (com `-u`, Atualização espelho). Arquivos que
faltam no destino são copiados, os que diferem no tamanho ou na data (por mais de 2 segundos) são
substituídos, e o que só existe no destino é excluído; com `-u` (`--update`), um arquivo do
destino mais novo que o da origem fica como está. A origem nunca é alterada, e nada é gravado nas
sincronizações nem nas configurações do app. A origem tem de ser uma pasta (o `copyto` aceita um
arquivo só); o destino é criado quando não existe. Duas pastas que se sobrepõem (a mesma pasta, ou
uma dentro da outra) são recusadas antes de qualquer mudança. Cópias e substituições rodam
primeiro, e as exclusões só se todas as cópias deram certo; senão nada é excluído e o código de
saída é 1. As exclusões vão para a Lixeira ou para a lixeira do serviço onde o destino tem uma,
com `--permanent` também. Onde excluir seria permanente (os mesmos lugares do `deletefile` e do
`purge`), o `sync` recusa antes de mudar qualquer coisa, a não ser com `--permanent`, que ali
exclui de vez. Itens ocultos são copiados e
excluídos como os outros, seja qual for "Exibir arquivos ocultos" no app, como nas listagens. Links e junções não são seguidos: um caminho
que é link em qualquer um dos lados fica como está, com o que há dentro, e um aviso diz isso.

Com `--dry-run`, o `sync` lista o que copiaria, substituiria e excluiria, cada exclusão dizendo se
vai para uma lixeira ou é permanente, e termina com os totais (com `-u`, também quantos arquivos
mais novos manteria); não muda nada, e um destino que não existe não é criado. Ele recusa
exclusões permanentes sem `--permanent`, como a execução de verdade. Com `--json`, os totais saem
como um objeto JSON na saída padrão, no lugar do resumo do fim: `bytes`, `seconds`,
`bytes_per_second`, `copied`, `replaced`, `deleted`, `kept`, `case_kept` e `errors`. O `--json` e o
`--dry-run` não podem ir juntos. As contagens são de arquivos e pastas.

Onde um lado não distingue maiúsculas e minúsculas, um item cujo nome difere do do outro lado só
nisso é tomado pelo mesmo item: os dois são comparados como um só, então ele é substituído,
mantido (com `-u`) ou deixado como está, e nunca excluído. Um arquivo e uma pasta não podem ser
pareados assim: a cópia do da origem falha e é informada como erro, e então nada é excluído. Os
discos do Windows e do macOS, o OneDrive, o Dropbox, o Telegram e o SMB não distinguem maiúsculas e
minúsculas, e o Google Drive mantém esses nomes separados. Nos servidores FTP, SFTP e WebDAV, no
MEGA, no B2 e no Seafile a linha de comando não tem como saber (um servidor FTP, SFTP ou WebDAV no
Windows não distingue), então ali o `sync` mantém um item escrito de outro jeito com o nome que tem
e nunca o exclui: cada um é informado, e os totais contam esses itens (`case_kept`). A janela
Sincronizar do app pareia os nomes nos discos e nuvens do mesmo jeito, mas não nos servidores.
Nomes que diferem só na forma como as letras acentuadas são codificadas (normalização Unicode) não
são pareados.

O `speedtest <pasta>` mede o envio e o download separadamente. Ele cria arquivos de dados
aleatórios no PC (um de 100 MiB, a não ser que `--size` e `--files` digam outra coisa; K, M e G
contam de 1024 em 1024), envia para uma pasta nova `oe-speedtest-…` dentro da pasta dada, baixa
de volta e confere que voltaram idênticos (tamanho e SHA-256); o código de saída é 1 quando não
voltaram. Em seguida ele exclui essa pasta de vez, após conferir que ela só tem os arquivos
dele; se tiver mais alguma coisa, deixa a pasta e diz onde ela está. O Ctrl+C para o teste e
ainda exclui as duas pastas; um segundo Ctrl+C, ou encerrar o processo, deixa essa pasta para trás
e a pasta temporária `oe-speedtest-…` no PC.

Com `--json`, o `copy`, o `copyto`, o `move` e o `moveto` mostram os totais como um objeto JSON
na saída padrão, no lugar do resumo do fim, o que ajuda a medir velocidade num script: `bytes`,
`seconds`, `bytes_per_second`, `copied` ou `moved`, `replaced`, `skipped`, `errors`, `transfers`
e `connections`, e nas movimentações também `partly_moved` e `kept`. O `sync`, o `speedtest`, o
`about` e o `size` também aceitam `--json`.

As mensagens saem no idioma do sistema. O código de saída é 0 quando tudo deu certo, 1 quando
houve erro (uma recusa também), 2 quando o comando foi digitado errado e 130 quando o Ctrl+C o
interrompeu (no Linux e no macOS o comando termina pelo próprio sinal, que o shell mostra como 130
no caso do Ctrl+C).

O Ctrl+C durante uma cópia, movimentação ou sincronização para o trabalho de forma limpa: os
arquivos que estavam sendo copiados são retirados e nada mais começa, então nenhum arquivo copiado
pela metade fica com o nome verdadeiro; a sincronização não exclui nada depois dele. Um segundo
Ctrl+C encerra o comando na hora. Arquivos grandes (16 MiB ou mais) copiados para o PC são
gravados com um nome temporário e renomeados quando completos, então nem encerrar o processo à
força deixa um arquivo quebrado com o nome verdadeiro.

No Windows, o instalador põe o `openexplorer-cli.exe` ao lado do app e acrescenta a pasta do app
ao PATH. Terminais que já estavam abertos não veem o PATH novo: abra outro. O `openexplorer-cli`
espera o comando terminar e mostra a saída como qualquer programa de console; Ctrl+C ou fechar o
terminal para o trabalho. Sem comando, ele mostra a ajuda. Desinstalar remove o programa e a
entrada do PATH.

O arquivo portátil não tem o `openexplorer-cli`. Passe o comando direto a ele: scripts e agentes
de IA que capturam a saída recebem tudo, mas digitado à mão o prompt pode voltar antes da saída,
então no PowerShell acrescente `| Out-String`:

```powershell
& .\OpenExplorer-<versão>-windows-x64-portable.exe listremotes --long | Out-String
```

## Compilar

Instale o Rust pelo [rustup](https://rustup.rs). O `rust-toolchain.toml` fixa a versão do
toolchain.

```
cargo build --release
cargo test --workspace
```

O framework de interface, [Rune](https://github.com/anomalyco/rune), vem da branch `dev`,
fixado no `Cargo.lock`.

## Licença

O Open Explorer é software livre, sob a [Licença Pública Geral GNU, versão 3](LICENSE) ou
qualquer versão posterior. Você pode usá-lo, compartilhá-lo, modificá-lo e vendê-lo. Quem
distribuir uma versão modificada tem de publicar o código dela sob a mesma licença.
