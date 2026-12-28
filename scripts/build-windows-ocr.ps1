# Build a local-only, self-contained fallback. No language downloads at run time.
param([Parameter(Mandatory=$true)][string]$Destination)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$vcpkgCommit = '588f8a06f26b084166d21bebed7c6498f2332ddc'
$dataCommit = '87416418657359cb625c412a48b6e1d6d41c29bd'
$files = @{
    'eng.traineddata' = '7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2'
    'heb.traineddata' = '11f9e43ab227f786352a50f75c94c2e9906f1baba86d93276da19da7ce0904db'
    'LICENSE' = 'cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30'
}
$repo = [IO.Path]::GetFullPath((Split-Path $PSScriptRoot -Parent)).TrimEnd('\') + '\'
$Destination = [IO.Path]::GetFullPath($Destination)
if ($Destination.StartsWith($repo, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Keep the OCR build outside the source checkout.'
}
if (Test-Path -LiteralPath $Destination) { throw 'Use a new OCR staging directory.' }
$build = Join-Path ([IO.Path]::GetTempPath()) ('lp-' + [guid]::NewGuid().ToString('N').Substring(0,8))
$triplet = 'x64-windows-static-release'
try {
    git init --quiet $build
    if ($LASTEXITCODE -ne 0) { throw 'Cannot initialize vcpkg checkout.' }
    git -C $build fetch --depth 1 --no-tags https://github.com/microsoft/vcpkg.git $vcpkgCommit
    if ($LASTEXITCODE -ne 0) { throw 'Cannot fetch pinned vcpkg source.' }
    git -C $build checkout --detach FETCH_HEAD
    if ($LASTEXITCODE -ne 0 -or (git -C $build rev-parse HEAD) -ne $vcpkgCommit) { throw 'vcpkg source mismatch.' }
    & (Join-Path $build 'bootstrap-vcpkg.bat') -disableMetrics
    if ($LASTEXITCODE -ne 0) { throw 'vcpkg bootstrap failed.' }
    # Core omits curl, archive and training tools. Leptonica only needs PNG.
    & (Join-Path $build 'vcpkg.exe') install "tesseract[core]:$triplet" "leptonica[core]:$triplet" --classic --clean-after-build --disable-metrics
    if ($LASTEXITCODE -ne 0) { throw 'Building offline OCR failed.' }
    $prefix = Join-Path $build "installed\$triplet"
    $data = Join-Path $Destination 'tessdata'
    $notices = Join-Path $Destination 'licenses'
    New-Item -ItemType Directory -Path $data,$notices -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $prefix 'tools\tesseract\tesseract.exe') -Destination $Destination
    Get-ChildItem -Path (Join-Path $prefix 'share\*\copyright') -File | ForEach-Object {
        Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $notices ($_.Directory.Name + '.txt'))
    }
    foreach ($port in 'tesseract','leptonica','libpng','zlib','libjpeg-turbo','tiff') {
        if (-not (Test-Path -LiteralPath (Join-Path $notices "$port.txt"))) { throw "Missing $port notice." }
    }
    foreach ($file in $files.Keys) {
        $path = Join-Path $data $file
        # GitHub's raw-file CDN can briefly return 503. Retry the pinned
        # URL without relaxing verification or substituting another model.
        $uri = "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/$dataCommit/$file"
        for ($attempt = 1; $attempt -le 5; $attempt++) {
            try {
                Invoke-WebRequest -Uri $uri -OutFile $path -TimeoutSec 90 -ErrorAction Stop
                break
            } catch {
                if ($attempt -eq 5) { throw }
                Write-Warning "OCR asset download failed for $file (attempt $attempt). Retrying."
                Start-Sleep -Seconds ([int][Math]::Pow(2, $attempt))
            }
        }
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $files[$file]) {
            throw "OCR data checksum mismatch for $file."
        }
    }
    $exe = Join-Path $Destination 'tesseract.exe'
    & $exe --version
    if ($LASTEXITCODE -ne 0) { throw 'The standalone OCR engine could not start.' }
    $languages = & $exe --tessdata-dir $data --list-langs
    if ($LASTEXITCODE -ne 0 -or 'eng' -notin $languages -or 'heb' -notin $languages) {
        throw 'English and Hebrew OCR models are required.'
    }
} finally {
    if (Test-Path -LiteralPath $build) { Remove-Item -Recurse -Force -LiteralPath $build }
}
