# Installs ssh-manager, its credentials helper and the desktop app for the current Windows user.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\install.ps1 [-Prefix <directory>]
param(
    # The desktop app looks for the command-line tool here, so a different prefix leaves it without one.
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\ssh-manager')
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

# The desktop app shares the catalog with the CLI, so it is rebuilt with it: an older app cannot show
# what a newer CLI records.
cargo build --release --locked -p ssh-manager-credentials -p ssh-manager -p ssh-manager-desktop
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
# Copies left behind by an earlier install while they were running.
Get-ChildItem -Path $Prefix -Filter '*.old' -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }

foreach ($name in 'ssh-manager-credentials', 'ssh-manager', 'ssh-manager-desktop') {
    $source = "target\release\$name.exe"
    $target = Join-Path $Prefix "$name.exe"
    if ((Test-Path -LiteralPath $target) -and
        (Get-FileHash -LiteralPath $source).Hash -eq (Get-FileHash -LiteralPath $target).Hash) {
        continue
    }
    $staging = Join-Path $Prefix ".$name.$([guid]::NewGuid().ToString('N')).exe"
    Copy-Item -LiteralPath $source -Destination $staging
    try {
        try {
            Move-Item -LiteralPath $staging -Destination $target -Force
        } catch {
            # Windows will not replace a running program, such as an MCP server an agent keeps open,
            # but lets it be renamed; the running copy keeps working and the next start uses the new one.
            Move-Item -LiteralPath $target -Destination "$target.$([guid]::NewGuid().ToString('N')).old" -Force
            Move-Item -LiteralPath $staging -Destination $target -Force
            Write-Host "$name 正在运行，重新启动后使用新版本。"
        }
    } finally {
        Remove-Item -LiteralPath $staging -Force -ErrorAction SilentlyContinue
    }
}
Write-Host "已安装到 $Prefix"

# The user PATH, so a new terminal finds ssh-manager without its full path.
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
$entries = @($path -split ';' | Where-Object { $_ })
if ($entries -notcontains $Prefix) {
    [Environment]::SetEnvironmentVariable('Path', (($entries + $Prefix) -join ';'), 'User')
    Write-Host "已把 $Prefix 加入用户 PATH，新打开的终端生效。"
}

# A Start menu entry for the desktop app.
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'ssh-manager.lnk'
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($shortcut)
$link.TargetPath = Join-Path $Prefix 'ssh-manager-desktop.exe'
$link.WorkingDirectory = $Prefix
$link.Description = 'ssh-manager'
$link.Save()
Write-Host "已在开始菜单添加 ssh-manager"
