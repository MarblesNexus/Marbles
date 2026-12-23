# Removes Marbles for the current user on Windows, in PowerShell:
#   irm https://marbles.nexus/uninstall.ps1 | iex
#
# It removes the program, its entry in the Start menu and the one under Installed apps. It
# never touches your wallet in the folder .marbles.
& {
    $ErrorActionPreference = 'Stop'
    $folder = Join-Path $env:LOCALAPPDATA 'Programs\Marbles'
    $link = Join-Path ([Environment]::GetFolderPath('Programs')) 'Marbles.lnk'
    $entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Marbles'
    $wallet = Join-Path $env:USERPROFILE '.marbles'
    try {
        if (Get-Process -Name 'Marbles' -ErrorAction SilentlyContinue) { throw 'Marbles is still running. Close it, then try again.' }
        $found = Test-Path -LiteralPath (Join-Path $folder 'Marbles.exe')
        # Only what the installer and the update button put there.
        foreach ($name in 'Marbles.exe', '.Marbles.exe.alt', 'README.txt', 'LICENSE.txt', 'THIRD-PARTY-LICENSES.txt', 'uninstall.ps1') {
            $path = Join-Path $folder $name
            if (Test-Path -LiteralPath $path) { Remove-Item -Force -LiteralPath $path }
        }
        if ((Test-Path -LiteralPath $folder) -and -not (Get-ChildItem -Force -LiteralPath $folder)) { Remove-Item -LiteralPath $folder }
        foreach ($path in $link, $entry) {
            if (Test-Path -LiteralPath $path) { Remove-Item -Force -LiteralPath $path }
        }
        if ($found) { Write-Host 'Done. Marbles was removed.' }
        else { Write-Host 'Marbles is not installed in the usual place. If you unpacked it yourself, just delete that folder.' }
        if (Test-Path -LiteralPath $wallet) {
            Write-Host "Your wallet is still in $wallet. Install Marbles again and it is back."
            Write-Host 'Delete that folder only if you have the 24 words on paper or no coins in it.'
            Write-Host 'Before that, turn off instant payments in Marbles and note the codes of shared accounts: the 24 words alone may not bring those back.'
        }
    } catch {
        Write-Host "Marbles was not removed completely: $($_.Exception.Message)" -ForegroundColor Red
    }
    # Opened from the Windows settings the window would close at once.
    if ($PSCommandPath) { Read-Host 'Press Enter to close' | Out-Null }
}
