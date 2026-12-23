# Installs or updates Marbles for the current user on Windows, in PowerShell:
#   irm https://marbles.nexus/install.ps1 | iex
#
# It loads one package from the same website, compares its checksum, puts the program in
# place and opens it. It needs no administrator and never touches your wallet. If something
# goes wrong before the program is in place, an older version stays as it was.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $base = 'https://marbles.nexus/download'
    $version = '@VERSION@'
    $sum = '@windows@'
    $uninstallSum = '@uninstall@'
    $file = "marbles-$version-windows.zip"
    $folder = Join-Path $env:LOCALAPPDATA 'Programs\Marbles'
    $program = Join-Path $folder 'Marbles.exe'
    $work = Join-Path ([IO.Path]::GetTempPath()) ('marbles-' + [Guid]::NewGuid())
    $installed = $false
    $fresh = @()
    try {
        if (-not [Environment]::Is64BitOperatingSystem) { throw 'Marbles needs a 64-bit Windows.' }
        if (Get-Process -Name 'Marbles' -ErrorAction SilentlyContinue) { throw 'Marbles is still running. Close it, then run this line again.' }
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        New-Item -ItemType Directory -Path $work | Out-Null
        $zip = Join-Path $work $file
        Write-Host "Downloading Marbles $version ..."
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$file" -OutFile $zip
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash -ne $sum) { throw 'The checksum is wrong. Nothing was changed.' }
        $uninstall = Join-Path $work 'uninstall.ps1'
        Invoke-WebRequest -UseBasicParsing -Uri 'https://marbles.nexus/uninstall.ps1' -OutFile $uninstall
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $uninstall).Hash -ne $uninstallSum) { throw 'The checksum is wrong. Nothing was changed.' }
        Expand-Archive -LiteralPath $zip -DestinationPath $work
        New-Item -ItemType Directory -Force -Path $folder | Out-Null
        # First everything next to its place, so a full disk is noticed before anything changes.
        # The program itself comes last.
        $files = @(Get-ChildItem -File -LiteralPath (Join-Path $work 'Marbles')) + @(Get-Item -LiteralPath $uninstall) | Sort-Object { $_.Name -eq 'Marbles.exe' }
        foreach ($f in $files) {
            $fresh += Join-Path $folder "$($f.Name).new"
            Copy-Item -Force -LiteralPath $f.FullName -Destination $fresh[-1]
        }
        foreach ($new in $fresh) {
            $place = $new.Substring(0, $new.Length - 4)
            if (Test-Path -LiteralPath $place) { [IO.File]::Replace($new, $place, [NullString]::Value) }
            else { [IO.File]::Move($new, $place) }
        }
        $installed = $true
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path ([Environment]::GetFolderPath('Programs')) 'Marbles.lnk'))
        $link.TargetPath = $program
        $link.WorkingDirectory = $folder
        $link.Save()
        # So Windows lists Marbles under Settings, Installed apps, with its own Uninstall button.
        $entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Marbles'
        $command = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $folder 'uninstall.ps1')`""
        New-Item -Force -Path $entry | Out-Null
        foreach ($pair in @('DisplayName', 'Marbles'), @('DisplayIcon', $program), @('Publisher', 'The Marbles project'), @('InstallLocation', $folder), @('UninstallString', $command)) {
            New-ItemProperty -Force -Path $entry -Name $pair[0] -Value $pair[1] -PropertyType String | Out-Null
        }
        foreach ($name in 'NoModify', 'NoRepair') { New-ItemProperty -Force -Path $entry -Name $name -Value 1 -PropertyType DWord | Out-Null }
        Write-Host 'Done. Marbles is in your Start menu.'
    } catch {
        if ($installed) { Write-Host "Marbles is installed in $folder, but not listed everywhere in Windows: $($_.Exception.Message)" -ForegroundColor Yellow }
        elseif (Test-Path -LiteralPath $program) { Write-Host "Marbles was not updated, the version you had is still there: $($_.Exception.Message)" -ForegroundColor Red }
        else { Write-Host "Marbles was not installed: $($_.Exception.Message)" -ForegroundColor Red }
    } finally {
        foreach ($path in @($work) + $fresh) {
            if (Test-Path -LiteralPath $path) { Remove-Item -Recurse -Force -LiteralPath $path -ErrorAction SilentlyContinue }
        }
    }
    if ($installed) {
        Write-Host 'Your wallet is protected by 24 words. Write them on paper, nobody can replace them.'
        try { Start-Process -FilePath $program -WorkingDirectory $folder }
        catch { Write-Host "Windows did not open Marbles: $($_.Exception.Message) You can open it yourself: $program" -ForegroundColor Yellow }
    }
}
