param(
    [string]$Version = "v0.9.18",
    [string]$OutDir = "dist"
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$stage = Join-Path $repo "$OutDir\larp-vr-$Version-standalone"
$zipPath = Join-Path $repo "$OutDir\larp-vr-$Version-standalone-win64.zip"

# Check the optical flow provider before replacing a previous stage.
$fg = Join-Path $PSScriptRoot "framegen\ofxr_ofa.dll"
if (-not (Test-Path -LiteralPath $fg -PathType Leaf)) { throw "Missing ofxr_ofa.dll" }

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

# Core executable, launcher & optional drop-in installer scripts
Copy-Item (Join-Path $repo "target\release\larp.exe") $stage -Force
# OSR is a local component. Both files live beside the host executable.
foreach ($file in @("ofxr_osr.dll", "RealVR.ini")) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "osr\$file") -Destination $stage
}
Copy-Item -LiteralPath $fg -Destination $stage
# A locally staged x64 loader supports runtimes outside the usual install paths.
$loader = Join-Path $repo "target\release\openxr_loader.dll"
if (Test-Path -LiteralPath $loader -PathType Leaf) {
    Copy-Item -LiteralPath $loader -Destination $stage
}
$guiLauncher = Join-Path $repo "vr-launcher\target\release\LarpVRLauncher.exe"
if (Test-Path $guiLauncher) {
    Copy-Item $guiLauncher $stage -Force
}
Set-Content -Path (Join-Path $stage "larp-vr-version.txt") -Value $Version -Encoding Ascii
Copy-Item (Join-Path $repo "vr-package\Launch-VR.cmd") $stage -Force
Copy-Item (Join-Path $repo "vr-package\Install-Over-LarpCity.cmd") $stage -Force
Copy-Item (Join-Path $repo "vr-package\Uninstall-VR.cmd") $stage -Force
Copy-Item (Join-Path $repo "VR-README.md") $stage -Force

Copy-Item (Join-Path $repo "vr-package\Install-PureDark-AFW.cmd") $stage -Force
Copy-Item (Join-Path $repo "LICENSE") $stage -Force

# Bundled DXIL replacement shaders (required)
$shadersSrc = Join-Path $repo "target\shader-replace"
if (-not (Test-Path $shadersSrc)) { throw "Missing $shadersSrc - run cargo build --release --bin larp first" }
Copy-Item $shadersSrc (Join-Path $stage "shader-replace") -Recurse -Force

# Bundled DirectX 12 Agility SDK (D3D12Core.dll)
$d3dSrc = Join-Path $repo "target\release\D3D12"
if (Test-Path $d3dSrc) {
    Copy-Item $d3dSrc (Join-Path $stage "D3D12") -Recurse -Force
}

# Bundled AMD FidelityFX (FSR + FSR-FG) & NVIDIA NGX (DLSS + DLSS-FG) runtimes if present
foreach ($sub in @("fsr", "dlss")) {
    $src = Join-Path $repo "target\release\$sub"
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $stage $sub) -Recurse -Force
    }
}

Compress-Archive -Path "$stage\*" -DestinationPath $zipPath -CompressionLevel Optimal
$sizeMb = [math]::Round((Get-Item $zipPath).Length / 1MB, 1)
Write-Output "Created standalone release zip: $zipPath ($sizeMb MB)"
