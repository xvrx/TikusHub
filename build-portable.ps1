$ErrorActionPreference = "Stop"

$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$sysPath  = [Environment]::GetEnvironmentVariable("Path", "Machine")
$env:PATH = "$env:USERPROFILE\.cargo\bin;$userPath;$sysPath"

Push-Location "$PSScriptRoot\src-tauri"
cargo test
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
Pop-Location

Push-Location $PSScriptRoot
npx tauri build --no-bundle
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
Pop-Location

$outDir = "$PSScriptRoot\portable"
New-Item -ItemType Directory -Force $outDir | Out-Null
Remove-Item "$outDir\WebView2Loader.dll", "$outDir\synergy-udp.exe" -ErrorAction SilentlyContinue

$destExe = "$outDir\tikusHub.exe"
try {
    Copy-Item "$PSScriptRoot\src-tauri\target\release\tikusHub.exe" $destExe -Force -ErrorAction Stop
} catch {
    $fallback = "$outDir\tikusHub-new.exe"
    Copy-Item "$PSScriptRoot\src-tauri\target\release\tikusHub.exe" $fallback -Force
    Write-Warning "portable\tikusHub.exe is currently running. Saved new build to $fallback — close TikusHub and rename it to tikusHub.exe."
}

Copy-Item "$PSScriptRoot\ui\brand.json" "$outDir\brand.json" -Force
Copy-Item "$PSScriptRoot\ui\brand-icon.png" "$outDir\brand-icon.png" -Force

Write-Host "`nSingle-EXE Portable package ready at: $outDir" -ForegroundColor Green
Get-ChildItem $outDir | Format-Table Name, Length -AutoSize
