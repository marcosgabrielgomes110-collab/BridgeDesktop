# BridgeDesktop — Setup Windows

```powershell
# 1. Instalar Rust
winget install Rustlang.Rustup
#   ou: https://rustup.rs

# 2. Instalar compilador C++ (necessário para o openh264)
winget install Microsoft.VisualStudio.2022.BuildTools `
  --override "--add Microsoft.VisualStudio.Workload.VCTools"

# 3. Clonar e buildar (estático, ~6 MB, zero DLLs)
git clone https://github.com/marcosgabrielgomes110-collab/BridgeDesktop.git
cd BridgeDesktop
powershell -File build.ps1 -release

# 4. Testar (headless, sem GPU)
.\target\release\bridgedesktop.exe host --test-pattern 1280x720 --fps 60

# 5. Rodar de verdade (host captura tela, cliente conecta)
.\target\release\bridgedesktop.exe host --port 9999 --fps 60 --password senha
.\target\release\bridgedesktop.exe connect 192.168.1.100:9999 --password senha
```

> `build.ps1` define `/MT` automaticamente — zero config manual.  
> `dumpbin /dependents bridgedesktop.exe` confirma: só DLLs do sistema.
