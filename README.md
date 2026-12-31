# PadMap

> **Descontinuado.** O PadMap não recebe mais novidades: o mapeamento de botões vai para o
> [PitWall HUD](https://guiracing.app), que vai importar os mapeamentos do PadMap. Este app continua
> disponível para download, bugs graves ainda recebem correção e PRs são bem-vindos.

Mapeador de controles para Windows 10/11: transforma botões, gatilhos, eixos e direcionais de
gamepads, volantes, joysticks e controles genéricos em teclas, atalhos, texto e ações de mouse.
Fica na bandeja do sistema e funciona com o foco em qualquer programa, inclusive jogos em tela
cheia.

Feito em Rust, com interface em [Slint](https://slint.dev).

## Compilar

Requer Rust estável (toolchain MSVC) no Windows 10/11 x64.

```
cargo build --release
```

O executável fica em `target\release\padmap.exe`. Um `.cargo/config.toml` local, fora do git,
pode mandar o build para outra pasta. As traduções (inglês e português do Brasil) são embutidas
no executável; não há arquivos extras para instalar.

## Uso

- O PadMap mapeia sempre que está aberto, com a janela aberta ou só na bandeja. "Pausar" para o
  mapeamento e "Retomar" volta: pelo botão da janela, pelo menu da bandeja ou pelo atalho global
  (Ctrl+Alt+P por padrão; dá para trocar em Configurações).
- `padmap.exe` abre a janela.
- `padmap.exe --autostart` é o modo usado pelo "Iniciar com o Windows": carrega a configuração
  e, se "Iniciar minimizado" estiver ligado, fica só na bandeja.
- A configuração fica em `%APPDATA%\PadMap\config.json`. Se ela estiver corrompida, é renomeada
  para `config.broken.json` e o PadMap recomeça com os valores padrão.
- Um registro de diagnóstico fica em `%APPDATA%\PadMap\padmap.log` (até ~512 KB; o anterior vai
  para `padmap.old.log`): controles conectando, janela minimizada/restaurada, para onde o foco
  voltou e, quando há botões apertados, quantas teclas foram enviadas ou recusadas e qual
  programa estava em primeiro plano.

## Como os controles são lidos

- **Controles compatíveis com Xbox** são lidos pelo XInput, que funciona com o PadMap em segundo
  plano (inclui vibração).
- **Volantes, joysticks, arcades e controles genéricos** são lidos pelo `gilrs`
  (Windows.Gaming.Input).

## Limitações conhecidas

- **O jogo continua vendo o controle original.** O PadMap acrescenta teclas, mas não esconde o
  controle dos outros programas. Escondê-lo exige um driver como o
  [HidHide](https://github.com/nefarius/HidHide), fora do escopo deste projeto.
- **Programas rodando como administrador não recebem as teclas** (limitação do `SendInput`/UIPI
  do Windows), a não ser que o PadMap também seja executado como administrador.
- **Alguns jogos com anti-cheat ignoram entrada simulada** e não reagem às teclas do PadMap.
- A vibração só funciona em controles compatíveis com Xbox; nos demais, o botão "Identificar"
  apenas destaca o controle na tela.

## Desenvolvimento

- **Versão:** basta mudar `version` no `Cargo.toml`. A tela Sobre e os metadados do `.exe`
  (Propriedades › Detalhes) usam esse valor. Toda correção sobe a versão: patch para
  correções, minor para novidades.
- **Código-fonte:** repositório [Guidcruz/padmap](https://github.com/Guidcruz/padmap), com uma
  tag `vX.Y.Z` por versão publicada.
- **Publicar:** cada versão vira uma release `vX.Y.Z` no repositório do código e dos downloads
  [Guidcruz/padmap](https://github.com/Guidcruz/padmap), com o arquivo chamado exatamente
  `PadMap.exe`, porque o link `releases/latest/download/PadMap.exe` depende desse nome. Nunca
  substitua o arquivo de uma release que já existe.
- **Traduções:** os textos das telas ficam nos arquivos `ui/*.slint` com `@tr("...")` (inglês) e
  a tradução em `lang/pt_BR/LC_MESSAGES/padmap.po`. Os textos que nascem no Rust (bandeja,
  notificações, mensagens) ficam em `src/i18n.rs`.
- **Ícones:** `assets/icon.ico` e `assets/icon-paused.ico` são gerados a partir do desenho em
  `src/icon.rs` com `cargo run --example gen_icons`.
- **Testes:** `cargo test` e `cargo clippy --all-targets`.
- **Diagnóstico** (pasta `examples/`, não entram no executável):
  - `probe`: lista os controles e mostra as entradas pelo `gilrs`;
  - `probe_bg`: lê os controles por XInput e DirectInput;
  - `raw_events`: mostra as entradas exatamente como o PadMap as recebe
    (com `PADMAP_TRACE=1`, também os eventos brutos do `gilrs`);
  - `rumble_test`: compara as formas de vibrar um controle Xbox;
  - `fg_probe`: mostra o programa em primeiro plano e qual regra de perfil automático ele ativa.

## Interface (Slint)

A interface do PadMap usa o [Slint](https://slint.dev), pela opção **GPLv3** da licença dele.
O widget `AboutSlint` segue na tela **Sobre**, acessível pelo menu principal do aplicativo.

## Licença

O PadMap é software livre, sob a **GNU GPL v3 ou posterior** (`GPL-3.0-or-later`); o texto está em
[LICENSE](LICENSE). © Guilherme Cruz.

O código do PadMap é GPL-3.0-or-later, mas o `.exe` distribuído inclui o Slint (GPL-3.0-only);
por isso o executável como um todo segue a GPL-3.0.

O nome e o logo "Gui Racing Apps" são marca e não entram na GPL.

## Contribuir e apoiar

- Bugs e sugestões: [issues](https://github.com/Guidcruz/padmap/issues).
- Gostou? Apoie pelo [Ko-fi](https://ko-fi.com/guilhermecruz).
