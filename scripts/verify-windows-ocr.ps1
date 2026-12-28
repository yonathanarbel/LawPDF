# Exercise the installed application with a clean working directory. Test the
# normal path and the exact offline engine used when Windows has no OCR pack.
param(
    [Parameter(Mandatory=$true)][string]$Executable,
    [Parameter(Mandatory=$true)][string]$EvidenceDirectory
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$fixtures = Join-Path (Split-Path $PSScriptRoot -Parent) 'tests\fixtures\ocr'
$before = $env:LAWPDF_OCR_ENGINE
try {
    foreach ($mode in 'auto','tesseract','hebrew') {
        $env:LAWPDF_OCR_ENGINE = if ($mode -eq 'tesseract') { 'tesseract' } else { 'auto' }
        $file = if ($mode -eq 'hebrew') { 'hebrew-scan.pdf' } else { 'scanned-law-review-sample.pdf' }
        $pdf = (Resolve-Path -LiteralPath (Join-Path $fixtures $file)).Path
        $output = Join-Path $EvidenceDirectory "installed-ocr-$mode.json"
        $arguments = @('--ocr-self-test','--pdf', ('"{0}"' -f $pdf), '--output', ('"{0}"' -f $output))
        if ($mode -eq 'hebrew') { $arguments += '--hebrew' }
        $child = Start-Process -FilePath $Executable -WorkingDirectory $EvidenceDirectory -ArgumentList $arguments -NoNewWindow -Wait -PassThru
        $report = Get-Content -LiteralPath $output -Raw -Encoding utf8 | ConvertFrom-Json
        if ($child.ExitCode -ne 0 -or $report.requirements_met -ne $true -or $report.pdf.words -lt 10) {
            Get-Content -LiteralPath $output -Raw -Encoding utf8
            throw "Installed OCR failed on the $mode scan."
        }
        if ($mode -ne 'auto' -and $report.pdf.word_boxes -lt 10) {
            throw "Missing positioned OCR words in $mode."
        }
        if ($mode -eq 'hebrew') {
            $hebrew = $report.pdf.preview -replace '[\u200B-\u200F\u202A-\u202E\u2066-\u2069]', ''
            if ($hebrew -notmatch 'בית\s+המשפט' -or $hebrew -notmatch 'סעיף' -or $hebrew -notmatch 'Contract') {
                Get-Content -LiteralPath $output -Raw -Encoding utf8
                throw 'The installed Hebrew and English models did not read the scan in logical order.'
            }
        }
        Write-Host "Installed $mode OCR passed with $($report.engine), $($report.pdf.words) words and $($report.pdf.word_boxes) boxes."
    }
} finally {
    $env:LAWPDF_OCR_ENGINE = $before
}
