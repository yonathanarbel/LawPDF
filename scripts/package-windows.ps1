param(
    [ValidateSet("debug", "release")]
    [string]$Configuration = "release",
    [string]$PackageRoot = ""
)

$ErrorActionPreference = "Stop"

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'C:\tmp\lawpdf-target' }
$targetDir = Join-Path $targetRoot $Configuration
$exeName = "lawpdf.exe"
$exePath = Join-Path $targetDir $exeName

if (-not (Test-Path $exePath)) {
    throw "Missing $exePath. Run cargo build --$Configuration first."
}

$distDir = if ($PackageRoot) {
    [System.IO.Path]::GetFullPath($PackageRoot)
}
else {
    Join-Path $repoRoot "dist"
}
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
$portableDir = Join-Path $distDir "LawPDF-portable"
$zipPath = Join-Path $distDir "LawPDF-windows-portable-x64.zip"

if (Test-Path $portableDir) {
    Remove-Item -Recurse -Force $portableDir
}
New-Item -ItemType Directory -Force -Path $portableDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $portableDir "fonts") | Out-Null

if ($env:LAWPDF_WINDOWS_OCR_DIR) {
    Copy-Item -LiteralPath $env:LAWPDF_WINDOWS_OCR_DIR -Destination (Join-Path $portableDir 'ocr') -Recurse
}

$nativeRuntimeSource = Join-Path $repoRoot "profile-models\lm2-native-catboost-runtime"
$fastTabRuntimeSource = Join-Path $repoRoot "profile-models\lm2-fasttab-runtime"
$contextRuntimeSource = Join-Path $repoRoot "profile-models\lm2-context-twopass-runtime"
$noteHeadRuntimeSource = Join-Path $repoRoot "profile-models\lm2-note-head-runtime"
$linkRankerRuntimeSource = Join-Path $repoRoot "profile-models\lm2-link-ranker-runtime"
$fastTabModelName = "fasttab-v1.onnx"
$nativeModelName = "lm2-catboost-augmented-epoch51lv-relabels-tc.cbm"
$nativeLibraryName = "catboostmodel.dll"
$contextModelName = "lm2-context-twopass-hgb-v1.json"
$contextArbiterModelName = "lm2-runtime-residual-rescue-v7.json"
$noteHeadModelName = "lm2-note-head-hgb-v1.json"
$linkRankerModelName = "lm2-footnote-link-ranker-hgb-v1.json"
$requiredRuntimeAssets = @(
    (Join-Path $fastTabRuntimeSource $fastTabModelName),
    (Join-Path $nativeRuntimeSource $nativeModelName),
    (Join-Path $nativeRuntimeSource $nativeLibraryName),
    (Join-Path $contextRuntimeSource $contextModelName),
    (Join-Path $contextRuntimeSource $contextArbiterModelName),
    (Join-Path $noteHeadRuntimeSource $noteHeadModelName),
    (Join-Path $linkRankerRuntimeSource $linkRankerModelName)
)
foreach ($asset in $requiredRuntimeAssets) {
    if (-not (Test-Path -LiteralPath $asset)) {
        throw "Missing promoted LM2 runtime asset: $asset. Run scripts\fetch-catboost-windows.ps1 first."
    }
}

Copy-Item -LiteralPath $exePath -Destination (Join-Path $portableDir $exeName) -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "assets\lawpdf.ico") -Destination (Join-Path $portableDir "lawpdf.ico") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "vendor\pdfium.dll") -Destination (Join-Path $portableDir "pdfium.dll") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "vendor\fonts\EBGaramond.ttf") -Destination (Join-Path $portableDir "fonts\EBGaramond.ttf") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "LICENSE") -Destination (Join-Path $portableDir "LICENSE") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "THIRD_PARTY_NOTICES.md") -Destination (Join-Path $portableDir "THIRD_PARTY_NOTICES.md") -Force
Push-Location $repoRoot
try {
    python tools/package_rust_notices.py --target x86_64-pc-windows-msvc --destination $portableDir
    if ($LASTEXITCODE -ne 0) { throw "Rust license packaging failed." }
} finally { Pop-Location }
Copy-Item -LiteralPath (Join-Path $repoRoot "release-manifest.json") -Destination (Join-Path $portableDir "release-manifest.json") -Force
Copy-Item -LiteralPath (Join-Path $repoRoot "third_party") -Destination (Join-Path $portableDir "third_party") -Recurse -Force

$nativeRuntimeDest = Join-Path $portableDir "profile-models\lm2-native-catboost-runtime"
$fastTabRuntimeDest = Join-Path $portableDir "profile-models\lm2-fasttab-runtime"
$contextRuntimeDest = Join-Path $portableDir "profile-models\lm2-context-twopass-runtime"
$noteHeadRuntimeDest = Join-Path $portableDir "profile-models\lm2-note-head-runtime"
$linkRankerRuntimeDest = Join-Path $portableDir "profile-models\lm2-link-ranker-runtime"
New-Item -ItemType Directory -Force -Path $nativeRuntimeDest | Out-Null
New-Item -ItemType Directory -Force -Path $fastTabRuntimeDest | Out-Null
New-Item -ItemType Directory -Force -Path $contextRuntimeDest | Out-Null
New-Item -ItemType Directory -Force -Path $noteHeadRuntimeDest | Out-Null
New-Item -ItemType Directory -Force -Path $linkRankerRuntimeDest | Out-Null
Copy-Item -LiteralPath (Join-Path $fastTabRuntimeSource $fastTabModelName) -Destination (Join-Path $fastTabRuntimeDest $fastTabModelName) -Force
Copy-Item -LiteralPath (Join-Path $nativeRuntimeSource $nativeModelName) -Destination (Join-Path $nativeRuntimeDest $nativeModelName) -Force
Copy-Item -LiteralPath (Join-Path $nativeRuntimeSource $nativeLibraryName) -Destination (Join-Path $nativeRuntimeDest $nativeLibraryName) -Force
Copy-Item -LiteralPath (Join-Path $contextRuntimeSource $contextModelName) -Destination (Join-Path $contextRuntimeDest $contextModelName) -Force
Copy-Item -LiteralPath (Join-Path $contextRuntimeSource $contextArbiterModelName) -Destination (Join-Path $contextRuntimeDest $contextArbiterModelName) -Force
Copy-Item -LiteralPath (Join-Path $noteHeadRuntimeSource $noteHeadModelName) -Destination (Join-Path $noteHeadRuntimeDest $noteHeadModelName) -Force
Copy-Item -LiteralPath (Join-Path $linkRankerRuntimeSource $linkRankerModelName) -Destination (Join-Path $linkRankerRuntimeDest $linkRankerModelName) -Force

$verifyWorkingDir = Join-Path ([System.IO.Path]::GetTempPath()) "lawpdf-package-runtime-verify"
New-Item -ItemType Directory -Force -Path $verifyWorkingDir | Out-Null
Push-Location $verifyWorkingDir
try {
    $runtimeStatus = Start-Process `
        -FilePath (Join-Path $portableDir $exeName) `
        -ArgumentList @("--lm2-runtime-status", "--require-native", "--require-context", "--require-arbiter", "--require-note-head", "--require-link-ranker") `
        -NoNewWindow `
        -PassThru `
        -Wait
    if ($runtimeStatus.ExitCode -ne 0) {
        throw "Packaged LawPDF did not load the complete CatBoost + context + residual rescue + footnote-link runtime."
    }
    $previousFastTab = $env:LAWPDF_LM2_FASTTAB
    $env:LAWPDF_LM2_FASTTAB = "1"
    try {
        $fastTabStatus = Start-Process `
            -FilePath (Join-Path $portableDir $exeName) `
            -ArgumentList @("--lm2-runtime-status", "--require-fasttab", "--require-context") `
            -NoNewWindow `
            -PassThru `
            -Wait
        if ($fastTabStatus.ExitCode -ne 0) {
            throw "Packaged LawPDF did not load the FastTab comparison runtime with context."
        }
    }
    finally {
        if ($null -eq $previousFastTab) {
            Remove-Item Env:LAWPDF_LM2_FASTTAB -ErrorAction SilentlyContinue
        }
        else {
            $env:LAWPDF_LM2_FASTTAB = $previousFastTab
        }
    }
}
finally {
    Pop-Location
}

if (Test-Path $zipPath) {
    Remove-Item -Force $zipPath
}
Compress-Archive -Path (Join-Path $portableDir "*") -DestinationPath $zipPath -Force

Write-Host "Portable package: $zipPath"
