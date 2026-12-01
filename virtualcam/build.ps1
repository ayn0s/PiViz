# Builds PiViz's two virtual cameras, each in 64-bit and 32-bit:
#   piviz-vcam.dll, piviz-vcam32.dll           "PiViz Virtual Camera" (the scene)
#   piviz-vcam-raw.dll, piviz-vcam-raw32.dll   "PiViz Raw Webcam" (the webcam passed through)
# and copies them next to piviz.exe in target\release and target\debug.
# Needs Visual Studio 2022 or its Build Tools, with "Desktop development with C++".
#   powershell -ExecutionPolicy Bypass -File virtualcam\build.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root "target\virtualcam"
New-Item -ItemType Directory -Force $out | Out-Null

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$msbuild = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\MSBuild.exe" | Select-Object -First 1
if (-not $msbuild) { throw "MSBuild not found: install Visual Studio 2022 Build Tools with C++." }

# Builds the softcam tree in $solution for both platforms and copies the DLLs as $name.dll and
# ${name}32.dll.
function Build-Camera($solution, $name) {
    $project = Join-Path $solution "src\softcam\softcam.vcxproj"
    foreach ($platform in "x64", "Win32") {
        & $msbuild $project /nologo /verbosity:minimal /p:Configuration=Release "/p:Platform=$platform" "/p:SolutionDir=$solution\"
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    Copy-Item (Join-Path $solution "dist\bin\x64\piviz-vcam.dll") (Join-Path $out "$name.dll") -Force
    Copy-Item (Join-Path $solution "dist\bin\Win32\piviz-vcam32.dll") (Join-Path $out "${name}32.dll") -Force
}

# The scene camera, straight from the sources.
Build-Camera (Join-Path $PSScriptRoot "softcam") "piviz-vcam"

# The raw webcam: the same sources with PIVIZ_CAMERA_RAW defined in PivizIdentity.h.
$raw = Join-Path $out "raw-src"
if (Test-Path $raw) { Remove-Item -Recurse -Force $raw }
New-Item -ItemType Directory -Force $raw | Out-Null
Copy-Item -Recurse (Join-Path $PSScriptRoot "softcam\src") $raw
$identity = Join-Path $raw "src\softcamcore\PivizIdentity.h"
$header = (Get-Content -Raw $identity) -replace "#pragma once", "#pragma once`r`n#define PIVIZ_CAMERA_RAW"
Set-Content -NoNewline -Encoding utf8 $identity $header
Build-Camera $raw "piviz-vcam-raw"

foreach ($profile in "release", "debug") {
    $dir = Join-Path $root "target\$profile"
    if (Test-Path $dir) { Copy-Item (Join-Path $out "*.dll") $dir -Force }
}
Write-Host "Built into $out"
