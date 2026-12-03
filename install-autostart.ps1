# Install tt-keyboard-sync into ~/.cargo/bin and start it at login via a
# Startup-folder shortcut (windows-subsystem exe: no console), with the
# keypress pulse on. Re-run after changing the code.
# Remove the shortcut to disable. Run:  powershell -File install-autostart.ps1
$dir = $PSScriptRoot
# Windows can't replace a running exe, and only one copy may drive the
# keyboard, so stop the old one first.
Stop-Process -Name tt-keyboard-sync -ErrorAction SilentlyContinue
cargo install --locked --path $dir
if ($LASTEXITCODE -ne 0) { throw "cargo install failed" }
$exe = "$env:USERPROFILE\.cargo\bin\tt-keyboard-sync.exe"
$lnk = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup\TT Keyboard Sync.lnk"
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$s.TargetPath = $exe
$s.Arguments = "--reactive --activity --log `"$dir\sync.log`""
$s.WorkingDirectory = $dir
$s.Save()
Start-Process $lnk
"Installed: $exe, started via $lnk"
