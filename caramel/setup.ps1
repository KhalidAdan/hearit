# Installs hearit's voice: its own Python, PyTorch, and the Caramel-2 weights.
# hearit runs this from its tray menu ("Install the voice..."). By hand:
#
#   powershell -ExecutionPolicy Bypass -File caramel\setup.ps1 -To sidecar\caramel
#
# About 5 GB to download and 7.5 GB on disk, all of it in that one folder.
# Every file is checked against a hash written down here. Run it again after a
# broken download and it carries on from where it stopped.

param(
    [Parameter(Mandatory)][string]$To,
    # Keep the window open after a failure, so it can be read.
    [switch]$Pause
)

$ErrorActionPreference = "Stop"

$PythonUrl = "https://github.com/astral-sh/python-build-standalone/releases/download/20261215/cpython-3.12.16%2B20261215-x86_64-pc-windows-msvc-install_only_stripped.tar.gz"
$PythonHash = "51ce1061f62891598a63d3adefd55d4e6381ac82f2d2dbc7fe352511789831da"

$WeightsUrl = "https://huggingface.co/naklecha/caramel-2/resolve/c9d3330b16626cbbf49339387c67386326aed792"
$Weights = [ordered]@{
    "config.json"         = "8e1d5c0363d9cc824d7ac4030c7e67234c4a518566d9ad15b9275b634d2b937e"
    "tokenizer.json"      = "f8984687e4a92a3503d521396d454b7d68e9fdaab2a0288eb3536c7c1aa4bc20"
    "voices.safetensors"  = "d7d9b56e15e1a2be6a4200cfae415a86f3c91ef6122a85a1a35ff747dd6f76f1"
    "vocoder.safetensors" = "ca9f684d651c06ce388a091300afac81675102c10a11b39f4454adc721fe1e73"
    "model.safetensors"   = "8b450164f911c252e4bf3c6814acc4baf7c1c77d9c991fa0c129da07a87ff08a"
}

function Test-Hash($path, $hash) {
    (Test-Path $path) -and ((Get-FileHash $path -Algorithm SHA256).Hash -eq $hash)
}

# A file only gets its real name once it is whole and its hash is right.
function Get-Checked($url, $path, $hash) {
    if (Test-Path $path) { return }
    $part = "$path.part"
    if (-not (Test-Hash $part $hash)) {
        curl.exe --fail --location --retry 5 --continue-at - --progress-bar --output $part $url
        if ($LASTEXITCODE -ne 0) { throw "The download stopped: $url" }
        if (-not (Test-Hash $part $hash)) {
            Remove-Item $part
            throw "The download was damaged: $url"
        }
    }
    Move-Item $part $path
}

function Install-Voice {
    New-Item -ItemType Directory -Force "$To\weights", "$To\temp" | Out-Null
    $root = (Resolve-Path $To).Path
    # pip unpacks in TEMP. Keep those gigabytes off a nearly full C: drive.
    $env:TEMP = $env:TMP = "$root\temp"

    Write-Host "`n1 of 3: Python"
    $python = "$root\python\python.exe"
    if (-not (Test-Path $python)) {
        Get-Checked $PythonUrl "$root\python.tar.gz" $PythonHash
        tar.exe -xzf "$root\python.tar.gz" -C $root
        if ($LASTEXITCODE -ne 0) { throw "Python didn't unpack." }
        Remove-Item "$root\python.tar.gz"
    }

    Write-Host "`n2 of 3: PyTorch (the big one)"
    & $python -I -m pip install --disable-pip-version-check --no-cache-dir --only-binary :all: --require-hashes -r "$PSScriptRoot\requirements.txt"
    if ($LASTEXITCODE -ne 0) { throw "PyTorch didn't install." }

    # The weights go last: hearit takes a finished model.safetensors to mean
    # that everything before it is in place.
    Write-Host "`n3 of 3: the voice"
    foreach ($file in $Weights.Keys) {
        Get-Checked "$WeightsUrl/$file" "$root\weights\$file" $Weights[$file]
    }
    Remove-Item -Recurse -Force "$root\temp"
}

try {
    Install-Voice
    Write-Host "`nDone. Select some text and press F10." -ForegroundColor Green
} catch {
    Write-Host "`n$_" -ForegroundColor Red
    Write-Host "Nothing is lost. Try again from hearit's tray menu, and it carries on from here."
    if ($Pause) { Read-Host "Press Enter to close" }
    exit 1
}
