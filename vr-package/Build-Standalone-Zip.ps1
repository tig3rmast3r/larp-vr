param(
    [string]$Version = "v0.9.18",
    [string]$OutDir = "dist",
    [switch]$IncludeOpenXRLoader,
    [string]$NonlinearPackage
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$loader = Join-Path $repo "target\release\openxr_loader.dll"
if ($IncludeOpenXRLoader -and -not (Test-Path -LiteralPath $loader -PathType Leaf)) {
    throw "Missing requested OpenXR loader at $loader"
}
$stage = Join-Path $repo "$OutDir\larp-vr-$Version-standalone"
$zipPath = Join-Path $repo "$OutDir\larp-vr-$Version-standalone-win64.zip"

# The trusted dual-executable release supplies the unchanged nonlinear runtime.
function Copy-NonlinearRuntime([string]$Package, [string]$Destination) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Package).Path)
    try {
        foreach ($required in @('larp.exe', 'lights/48e74d16cbfa45e3.dxil', 'lights/48e74d16cbfa45e3.key',
                                'shader-replace/191ecaed66eea3b1.compute.dxil')) {
            if (!$archive.GetEntry("nonlinear/$required")) { throw "Missing nonlinear/$required" }
        }
        if (!$Destination) { return }
        foreach ($entry in $archive.Entries) {
            if ($entry.FullName -ne "bindings.ini" -and $entry.FullName -notmatch '^nonlinear/(larp\.exe|dxc\.exe|dxcompiler\.dll|dxil\.dll|bindings\.ini|D3D12/(D3D12Core|d3d12SDKLayers)\.dll|(gs-cache|lights|shader-replace|shader-replace/nvidia-od)/[a-z0-9_.-]+\.(hlsl|hlsli|dxil|key|cbvs|srvs|tsrvs|tuavs|views|interface|md))$') { continue }
            $path = Join-Path $Destination $entry.FullName
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $path)
        }
    } finally { $archive.Dispose() }
}
if ($NonlinearPackage) { Copy-NonlinearRuntime $NonlinearPackage '' }

# Check the optical flow provider before replacing a previous stage.
$fg = Join-Path $PSScriptRoot "framegen\ofxr_ofa.dll"
if (-not (Test-Path -LiteralPath $fg -PathType Leaf)) { throw "Missing ofxr_ofa.dll" }

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

if ($NonlinearPackage) { Copy-NonlinearRuntime $NonlinearPackage $stage }

# Core executable, launcher & optional drop-in installer scripts
Copy-Item (Join-Path $repo "target\release\larp.exe") $stage -Force
if ($IncludeOpenXRLoader) {
    Copy-Item -LiteralPath $loader -Destination $stage
}
# OSR is a local component. Both files live beside the host executable.
foreach ($file in @("ofxr_osr.dll", "RealVR.ini")) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "osr\$file") -Destination $stage
}
Copy-Item -LiteralPath $fg -Destination $stage
foreach ($provider in 'osr','framegen') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot "$provider\src\OFXR-LGPL-3.0.txt") -Destination (Join-Path $stage "$provider-LGPL-3.0.txt")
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
Copy-Item (Join-Path $PSScriptRoot "RELEASE-NOTES.md") $stage -Force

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
