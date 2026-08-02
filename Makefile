# BridgeDesktop — Makefile
SHELL := /bin/bash
# Uso rápido:
#   make            -> build da GUI (debug)
#   make run        -> abre a GUI
#   make host       -> inicia o host (CLI)
#   make connect A=ip:porta P=senha
#   make test       -> testes (sem GUI, mais rápido)
#   make headless   -> binário estático musl (host/client, zero deps)

CARGO      ?= cargo
BIN        := bridgedesktop
MUSL       := x86_64-unknown-linux-musl
DIST_DIR   ?= $(CURDIR)/../bin

# Parâmetros opcionais para os alvos de execução
PORT       ?= 9999
MONITOR    ?= 0
FPS        ?= 60
A          ?= 127.0.0.1:9999
P          ?=

LOG        ?= build.log

.PHONY: all build release run gui host connect test test-gui clippy fmt \
        headless headless-musl headless-cross headless-run musl-target log \
        final-bin final-bin-headless clean help

all: build

## build (debug, com GUI)
build:
	$(CARGO) build

## build salvando toda a saida (stdout+stderr) em $(LOG) para inspecao
log:
	@echo "gravando log em $(LOG) ..."
	@$(CARGO) build 2>&1 | tee $(LOG); echo "exit=$${PIPESTATUS[0]}" | tee -a $(LOG)
	@echo "log salvo: $(LOG)"

## build otimizado (release, com GUI)
release:
	$(CARGO) build --release

## binário final para distribuir: release com GUI, stripado, copiado para $(DIST_DIR)
final-bin:
	@echo "compilando release (GUI)..."
	$(CARGO) build --release
	@mkdir -p "$(DIST_DIR)"
	@cp -f "target/release/$(BIN)" "$(DIST_DIR)/$(BIN)"
	@strip "$(DIST_DIR)/$(BIN)" 2>/dev/null || true
	@chmod +x "$(DIST_DIR)/$(BIN)"
	@echo "binário final: $(DIST_DIR)/$(BIN)"
	@ls -lh "$(DIST_DIR)/$(BIN)"

## binário final HEADLESS estático (musl via container 'cross'): host/client, zero deps
## copiado para $(DIST_DIR)/$(BIN)-headless. Requer: cargo install cross + docker/podman.
final-bin-headless:
	@command -v cross >/dev/null 2>&1 || { echo "instale 'cross': cargo install cross (requer docker/podman)"; exit 1; }
	@echo "compilando release estático (musl, headless)..."
	cross build --release --no-default-features --target $(MUSL)
	@mkdir -p "$(DIST_DIR)"
	@cp -f "target/$(MUSL)/release/$(BIN)" "$(DIST_DIR)/$(BIN)-headless"
	@strip "$(DIST_DIR)/$(BIN)-headless" 2>/dev/null || true
	@chmod +x "$(DIST_DIR)/$(BIN)-headless"
	@echo "binário final estático: $(DIST_DIR)/$(BIN)-headless"
	@ls -lh "$(DIST_DIR)/$(BIN)-headless"
	@echo "deps de runtime:"; ldd "$(DIST_DIR)/$(BIN)-headless" 2>/dev/null || echo "  (estático — sem dependências dinâmicas)"

## abre a GUI (debug)
run gui:
	$(CARGO) run -- gui

## inicia o host via CLI (senha gerada se P vazio)
host:
	$(CARGO) run --no-default-features -- host --port $(PORT) --monitor $(MONITOR) --fps $(FPS) $(if $(P),--password $(P),)

## conecta como cliente de terminal: make connect A=ip:porta P=senha
connect:
	@test -n "$(P)" || (echo "defina a senha: make connect A=$(A) P=suasenha" && exit 1)
	$(CARGO) run --no-default-features -- connect $(A) --password $(P)

## testes rápidos (sem compilar a GUI)
test:
	$(CARGO) test --no-default-features

## testes incluindo a feature GUI
test-gui:
	$(CARGO) test

## lint
clippy:
	$(CARGO) clippy --no-default-features --tests

## formata
fmt:
	$(CARGO) fmt

## instala o target musl (uma vez)
musl-target:
	rustup target add $(MUSL)

## binário headless release em glibc (host/client, sem GUI) — funciona sem toolchain extra
headless:
	$(CARGO) build --release --no-default-features
	@echo "binário: target/release/$(BIN)  (glibc; portátil em desktops Linux)"

## binário headless ESTÁTICO musl — requer o cross-compilador C++ x86_64-linux-musl-g++
## Arch: instale um toolchain musl-cross (AUR) OU use 'make headless-cross' (container).
headless-musl: musl-target
	@command -v x86_64-linux-musl-g++ >/dev/null 2>&1 || { \
	  echo "ERRO: 'x86_64-linux-musl-g++' não encontrado."; \
	  echo "openh264 é C++ e precisa de um cross-compilador musl C++."; \
	  echo "Opções:"; \
	  echo "  1) make headless-cross   (usa container 'cross', zero toolchain no host)"; \
	  echo "  2) instalar um musl-cross toolchain (ex.: AUR musl-cross) e refazer"; \
	  exit 1; }
	CC_x86_64_unknown_linux_musl=x86_64-linux-musl-gcc \
	CXX_x86_64_unknown_linux_musl=x86_64-linux-musl-g++ \
	$(CARGO) build --release --no-default-features --target $(MUSL)
	@echo "binário estático: target/$(MUSL)/release/$(BIN)"

## binário estático musl via container (requer 'cross' + docker/podman): cargo install cross
headless-cross:
	@command -v cross >/dev/null 2>&1 || { echo "instale 'cross': cargo install cross"; exit 1; }
	cross build --release --no-default-features --target $(MUSL)
	@echo "binário estático: target/$(MUSL)/release/$(BIN)"

## roda o binário headless (glibc). ex.: make headless-run ARGS='host --port 9999'
headless-run:
	./target/release/$(BIN) $(ARGS)

## limpa artefatos
clean:
	$(CARGO) clean

help:
	@echo "Alvos: build log release final-bin final-bin-headless run gui host connect"
	@echo "       test test-gui clippy fmt headless headless-musl headless-cross headless-run clean"
	@echo "Vars:  PORT=$(PORT) MONITOR=$(MONITOR) FPS=$(FPS) A=$(A) P=<senha> ARGS=<args> LOG=$(LOG) DIST_DIR=$(DIST_DIR)"
