# Builds Parlo, fetches the two engines and installs to %LOCALAPPDATA%\Programs\Parlo.
# Safe to run again after changing the code: settings and models are kept.
# With -Package it installs nothing and makes target\parlo-windows-x64.zip, the release download.
param([switch]$Package)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-Location $PSScriptRoot
$dest = "$env:LOCALAPPDATA\Programs\Parlo"
$cache = "$PSScriptRoot\target\engines"

# Pinned: src/worker.rs mirrors the struct layouts of exactly these builds.
$engines = @(
    @{
        name = 'speech'
        url  = 'https://github.com/handy-computer/transcribe.cpp/releases/download/v0.6.0/transcribe-native-0.6.0-windows-x86_64-cpu-vulkan.tar.gz'
        sha  = 'D30604227513B5B6545544940806379B5D4E2349EFD47265D4DB6611CDAB453F'
        dlls = 'transcribe', 'ggml', 'ggml-base', 'ggml-vulkan', 'ggml-cpu-alderlake', 'ggml-cpu-haswell', 'ggml-cpu-x64'
    },
    @{
        name = 'translate'
        url  = 'https://github.com/ggml-org/llama.cpp/releases/download/b13327/llama-b13327-bin-win-vulkan-x64.zip'
        sha  = '987EA7DB1B48EB716E707734F64CE2C39DFB08BEC861F4CF56EB0890D3858D3E'
        dlls = 'llama', 'ggml', 'ggml-base', 'ggml-vulkan', 'ggml-cpu-alderlake', 'ggml-cpu-haswell', 'ggml-cpu-x64', 'libomp'
    }
)

cargo build --release --locked
if ($LASTEXITCODE) { throw 'The build failed' }

foreach ($e in $engines) {
    $ready = "$cache\$($e.name)"
    $archive = "$cache\$(Split-Path $e.url -Leaf)"
    $files = "$ready.files"
    New-Item -ItemType Directory -Force $ready, $files | Out-Null
    if (-not (Test-Path $archive) -or (Get-FileHash $archive).Hash -ne $e.sha) {
        Write-Host "Downloading the $($e.name) engine"
        Invoke-WebRequest $e.url -OutFile $archive
        if ((Get-FileHash $archive).Hash -ne $e.sha) { throw "$archive doesn't match its checksum" }
    }
    & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $files
    if ($LASTEXITCODE) { throw "Couldn't unpack $archive" }
    foreach ($d in $e.dlls) {
        $dll = Get-ChildItem $files -Recurse -Filter "$d.dll" | Select-Object -First 1
        if (-not $dll) { throw "$d.dll is missing from $archive" }
        Copy-Item $dll.FullName $ready -Force
    }
    # Also beside the build output, so `cargo run --release` works.
    New-Item -ItemType Directory -Force "target\release\$($e.name)" | Out-Null
    Copy-Item "$ready\*.dll" "target\release\$($e.name)" -Force
}

if ($Package) {
    $files = "$PSScriptRoot\target\package"
    $zip = "$PSScriptRoot\target\parlo-windows-x64.zip"
    if (Test-Path $files) { Remove-Item $files -Recurse -Force }
    if (Test-Path $zip) { Remove-Item $zip -Force }
    New-Item -ItemType Directory -Force $files | Out-Null
    Copy-Item 'target\release\parlo.exe', 'assets\THIRD-PARTY.txt' $files
    foreach ($e in $engines) {
        New-Item -ItemType Directory "$files\$($e.name)" | Out-Null
        foreach ($d in $e.dlls) { Copy-Item "$cache\$($e.name)\$d.dll" "$files\$($e.name)" }
    }
    # Named one by one: with "." every path in the archive would start with "./".
    & "$env:SystemRoot\System32\tar.exe" -a -cf $zip -C $files (Get-ChildItem $files -Name)
    if ($LASTEXITCODE) { throw "Couldn't make $zip" }
    Write-Host "Made $zip"
    exit
}

# Close a running copy, including its engine processes, so the files can be replaced.
$old = "$dest\parlo.exe"
$firstInstall = -not (Test-Path $old)
if (Get-Process parlo -ErrorAction SilentlyContinue) {
    & "$PSScriptRoot\target\release\parlo.exe" --quit | Out-Null
    for ($i = 0; $i -lt 30 -and (Get-Process parlo -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 100 }
    Get-Process parlo -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 300
}

foreach ($e in $engines) {
    New-Item -ItemType Directory -Force "$dest\$($e.name)" | Out-Null
    Copy-Item "$cache\$($e.name)\*.dll" "$dest\$($e.name)" -Force
}
Copy-Item 'target\release\parlo.exe' $dest -Force

$link = (New-Object -ComObject WScript.Shell).CreateShortcut("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Parlo.lnk")
$link.TargetPath = $old
$link.WorkingDirectory = $dest
$link.Save()

# On by default; after that the switch in Settings decides.
if ($firstInstall) {
    Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' Parlo "`"$old`""
}

Start-Process $old
$size = (Get-ChildItem $dest -Recurse -File | Measure-Object Length -Sum).Sum / 1MB
Write-Host ("Installed to {0} ({1:N0} MB)" -f $dest, $size)
