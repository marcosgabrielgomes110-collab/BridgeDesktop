<div align="center">

# 🌉 BridgeDesktop

### Acesso remoto de desktop P2P — leve, criptografado e sem servidores intermediários.

_Uma ponte direta entre duas máquinas. Sua tela, seu mouse, seu teclado — em qualquer lugar._

[![Rust](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%2F%20X11-1793D1?logo=linux&logoColor=white)]()
[![Codec](https://img.shields.io/badge/Codec-H.264-red)]()
[![Crypto](https://img.shields.io/badge/Crypto-ChaCha20--Poly1305-4B0082)]()
[![License](https://img.shields.io/badge/License-MIT-green)]()

</div>

---

## ✨ O que é?

**BridgeDesktop** é uma solução de _remote desktop_ ponto a ponto escrita em **Rust**. Ela captura
a tela de uma máquina (o **host**), codifica em **H.264**, transmite por **UDP criptografado** e
injeta de volta os eventos de mouse/teclado enviados pelo **cliente** — tudo com foco obsessivo em
**baixa latência**.

Sem contas, sem nuvem, sem intermediários: apenas um `ip:porta` e uma senha.

> 🔒 Todo o tráfego é cifrado com **ChaCha20-Poly1305** e a chave é derivada da sua senha via
> **PBKDF2-HMAC-SHA256** (100k iterações).

---

## 🚀 Destaques

| Recurso | Descrição |
|---|---|
| ⚡ **Baixa latência** | Conversão direta RGB→YUV420p e loop de envio cadenciado (60 FPS por padrão). |
| 🛡️ **Criptografia AEAD** | ChaCha20-Poly1305 com nonce incremental; nada trafega em texto claro. |
| 🧩 **FEC por XOR** | Fragmentação UDP com paridade que recupera **1 fragmento perdido** por quadro sem retransmissão. |
| 🎥 **Codec H.264** | Compressão via `openh264` com pedido de _keyframe_ sob perda severa. |
| 🖥️ **Captura** | DXGI Desktop Duplication (Windows) ou X11 nativa com SHM (Linux). |
| 🖱️ **Injeção de entrada** | Mouse e teclado reproduzidos no host com mapeamento de coordenadas _letterbox_. |
| 🪟 **GUI + CLI** | Interface gráfica em **Slint** ou modo terminal 100% _headless_. |
| 📦 **Binário estático** | Build `musl` opcional: um único arquivo, zero dependências de runtime. |

---

## 🏗️ Arquitetura

```
                           ┌──────────────────────────────────────┐
        ┌── captura X11 ──►│                HOST                  │
        │                  │  capture → RGB→YUV → H.264 encode    │
   ┌────┴─────┐            │                    │                 │
   │  Tela    │            │            fragment + FEC (XOR)      │
   │  remota  │            │                    │                 │
   └──────────┘            │        🔒 ChaCha20-Poly1305          │
                           └────────────────────┬─────────────────┘
                                                │  UDP
                                    (rede / internet)
                                                │
                           ┌────────────────────┴─────────────────┐
                           │              CLIENTE                 │
                           │  reassemble ← decrypt ← recv UDP     │
   ┌──────────┐            │        │                             │
   │  mouse/  │─ eventos ─►│  H.264 decode → render               │
   │  teclado │            │  input mapping (letterbox) ─────────►│─► de volta ao host
   └──────────┘            └──────────────────────────────────────┘
```

### 📂 Estrutura do código

```
src/
├── main.rs              # ponto de entrada
├── cli.rs               # subcomandos: gui | host | connect
├── core/                # blocos reutilizáveis (sem I/O)
│   ├── crypto.rs        #   ChaCha20-Poly1305 + PBKDF2
│   ├── codec.rs         #   RGB↔YUV420p + wrapper H.264 (openh264)
│   └── input.rs         #   serialização de eventos de entrada
├── protocol/            # a "linguagem" da ponte
│   ├── packet.rs        #   enquadramento, fragmentação e FEC
│   └── transport.rs     #   transporte UDP criptografado
├── host/                # lado da máquina remota
│   ├── capture.rs       #   captura de tela X11
│   ├── inject.rs        #   injeção de mouse/teclado
│   └── server.rs        #   loop principal de streaming
├── client/              # lado da máquina local
│   ├── session.rs       #   sessão de rede
│   └── mapping.rs       #   mapeamento de coordenadas letterbox
└── gui/                 # frontend gráfico (Slint)
```

### 🔬 Detalhes internos

As partes mais delicadas do pipeline:

| Componente | O que faz |
|---|---|
| **RGB→YUV** | Conversão direta de RGB para YUV420p otimizada para latência. |
| **FEC** | Fragmentação UDP com paridade FEC (XOR) para recuperar perdas. |
| **Letterbox** | Mapeamento de coordenadas do mouse respeitando o _aspect ratio_. |
| **Captura** | DXGI (Windows) ou X11/SHM (Linux) — baixa latência, sem deps pesadas. |
| **Server loop** | Loop do servidor mantendo 60 FPS, processando input e enviando frames. |

---

## 📋 Pré-requisitos

- **Rust** 1.97+ (edição 2024) e Cargo — instale via [rustup](https://rustup.rs/).

### Linux
- **X11** com extensões RandR e SHM (captura de tela nativa).
- Para a **GUI**: um servidor gráfico ativo (backend `winit` + renderer por software).
- **Opcional** (build estático `musl`): [`cross`](https://github.com/cross-rs/cross) + Docker/Podman.

### Windows
- **MSVC Build Tools** (Visual Studio 2022 ou Build Tools for Visual Studio).
- GPU com **DXGI 1.2+** (qualquer GPU desde ~2012; necessário para captura de tela).
- Execute como **usuário da sessão de desktop** (não como serviço) — a injeção de input requer a mesma sessão.
- **Build estático** (zero DLLs, `.exe` único de ~5-8 MB):

```powershell
# Headless (host + cliente, sem GUI)
powershell -File build.ps1 -release

# Com GUI (Slint + winit)
powershell -File build.ps1 -release -gui
```

> O script define `CFLAGS=/MT CXXFLAGS=/MT` automaticamente e confirma se o `.exe` ficou sem dependências de runtime.

---

## 📦 Instalação & Build

```bash
# clone o repositório
git clone <url-do-repo> && cd BridgeDesktop

# build de desenvolvimento (com GUI)
make build          # ou: cargo build

# build otimizado para produção (com GUI)
make release        # ou: cargo build --release

# binário headless (sem GUI, host/client via CLI) — glibc portátil
make headless

# binário final estático musl (zero dependências de runtime)
make final-bin-headless
```

Os binários finais são copiados para `../bin/` (`bridgedesktop` e `bridgedesktop-headless`).

---

## 🎮 Como usar

O executável tem três modos, acessíveis por subcomandos.

### 1️⃣ GUI (padrão)

Abre o inicializador gráfico que controla host e cliente:

```bash
make run
# ou
cargo run -- gui
```

### 2️⃣ Host — compartilhar esta máquina

Inicia a captura + streaming. Se você não informar uma senha, uma será gerada e exibida:

```bash
make host                          # porta 9999, monitor 0, 60 FPS
make host PORT=8000 FPS=30 P=minhasenha

# equivalente sem Makefile:
cargo run --no-default-features -- host --port 9999 --monitor 0 --fps 60 --password minhasenha
```

Opções do subcomando `host`:

| Flag | Padrão | Descrição |
|---|---|---|
| `--password`, `-p` | _(aleatória)_ | Senha de conexão. |
| `--port` | `9999` | Porta UDP de escuta. |
| `--monitor` | `0` | Índice do monitor a capturar. |
| `--fps` | `60` | Quadros por segundo alvo. |
| `--bitrate` | `0` (auto) | Bitrate alvo do encoder H.264. |

### 3️⃣ Connect — acessar uma máquina remota

Conecta a um host informando `ip:porta` e a senha:

```bash
make connect A=192.168.0.42:9999 P=minhasenha

# equivalente sem Makefile:
cargo run --no-default-features -- connect 192.168.0.42:9999 --password minhasenha
```

> 💡 A senha do cliente **deve** ser exatamente a mesma configurada no host — ela é a chave da
> criptografia ponta a ponta.

---

## 🛠️ Desenvolvimento

```bash
make test        # testes rápidos (sem compilar a GUI)
make test-gui    # testes incluindo a feature GUI
make clippy      # lint com clippy
make fmt         # formata o código
make help        # lista todos os alvos e variáveis
```

O crate expõe a _feature_ `gui` (ativa por padrão). Compilar com `--no-default-features` remove o
Slint e produz um binário puramente CLI/headless.

---

## 🔐 Notas de segurança

- A chave simétrica é derivada da senha com **PBKDF2-HMAC-SHA256** (100.000 iterações).
- Os pacotes usam **ChaCha20-Poly1305** (AEAD): confidencialidade **e** integridade.
- Formato de transmissão por pacote: `nonce(12B) + ciphertext + tag(16B)`.
- Use **senhas fortes** — elas são a única barreira entre a sua sessão e a rede.

---

## 🗺️ Roadmap

- [x] Suporte básico a Windows (captura DXGI via `xcap`).
- [ ] Suporte a Wayland (captura via PipeWire).
- [ ] Áudio remoto.
- [ ] Transferência de arquivos pela ponte.
- [ ] Descoberta automática de hosts na LAN.

---

<div align="center">

Feito com 🦀 **Rust** e uma obsessão por baixa latência.

</div>
