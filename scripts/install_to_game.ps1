param(
    [string]$GameDir = "",
    [string]$DllPath = "",
    [switch]$SkipConfigUpdate
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot

function Find-UmaGameDir {
    $candidates = New-Object System.Collections.Generic.List[string]
    $steamRoots = New-Object System.Collections.Generic.List[string]

    try {
        $regPath = (Get-ItemProperty -Path "HKCU:\Software\Valve\Steam" -Name "SteamPath" -ErrorAction SilentlyContinue).SteamPath
        if ($regPath) { $steamRoots.Add($regPath) }
    } catch {}
    $steamRoots.Add("C:\Program Files (x86)\Steam")
    $steamRoots.Add("C:\Program Files\Steam")

    foreach ($root in ($steamRoots | Select-Object -Unique)) {
        if (-not $root) { continue }
        $candidates.Add((Join-Path $root "steamapps\common\UmamusumePrettyDerby_Jpn"))
        $vdf = Join-Path $root "steamapps\libraryfolders.vdf"
        if (Test-Path $vdf) {
            foreach ($m in [regex]::Matches((Get-Content -Path $vdf -Raw -Encoding UTF8), '"path"\s+"([^"]+)"')) {
                $lib = $m.Groups[1].Value -replace '\\\\', '\'
                $candidates.Add((Join-Path $lib "steamapps\common\UmamusumePrettyDerby_Jpn"))
            }
        }
    }

    foreach ($dir in ($candidates | Select-Object -Unique)) {
        if (Test-Path (Join-Path $dir "hachimi")) {
            return $dir
        }
    }
    return ""
}

if (-not $GameDir) {
    $GameDir = Find-UmaGameDir
}
if (-not $GameDir) {
    throw 'Game directory with Hachimi not found automatically. Pass it explicitly: -GameDir "<path>\UmamusumePrettyDerby_Jpn"'
}

if (-not $DllPath) {
    $candidates = @(
        (Join-Path $RepoRoot "target\release\hachimi_ura_pc.dll"),
        (Join-Path $RepoRoot "target\x86_64-pc-windows-gnu\release\hachimi_ura_pc.dll"),
        (Join-Path $RepoRoot "target\x86_64-pc-windows-msvc\release\hachimi_ura_pc.dll")
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) {
            $DllPath = $c
            break
        }
    }
}

if (-not $DllPath -or -not (Test-Path $DllPath)) {
    throw "Compiled hachimi_ura_pc.dll not found. Build first with: cargo build --release"
}

$HachimiDir = Join-Path $GameDir "hachimi"
if (-not (Test-Path $HachimiDir)) {
    throw "Hachimi directory not found: $HachimiDir"
}

$DestDll = Join-Path $HachimiDir "hachimi_ura_pc.dll"
Copy-Item -Path $DllPath -Destination $DestDll -Force
Write-Host "Installed DLL: $DestDll ($((Get-Item $DestDll).Length) bytes)"

$DataDir = Join-Path $HachimiDir "uma_so"
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
$CfgFile = Join-Path $DataDir "ai_search.txt"
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
if (-not (Test-Path $CfgFile)) {
    $defaultIni = @"
# hachimi_ura_pc hot-reload config (checked every 2 seconds, no restart needed for enabled/observe_only)
enabled=true
# Set observe_only=true for Stage 1/2 read-only hook verification (returns original game weights)
observe_only=false
# Set hooks_enabled=false for Stage 0 pure read-only probe (no hooks installed; requires restart)
hooks_enabled=true
# Decision mode: search (MCTS) or hand (static distilled policy)
mode=search
# MCTS simulations per turn (PC default 8192; tunable 16..65536; 0=hand)
search_n=8192
# UCB group size (default 256; tunable 8..4096)
group_size=256
# Rayon worker threads (default 16; tunable 1..32; requires restart)
threads=16
# Max main-thread turn-sync wait in ms (default 8000; tunable 100..30000)
wait_ms=8000
# Optional MCTS for advice/event (default false: uses fast heuristic)
advice_search=false
event_search=false
"@
    [System.IO.File]::WriteAllText($CfgFile, $defaultIni, $utf8NoBom)
    Write-Host "Created default config: $CfgFile"
}

if (-not $SkipConfigUpdate) {
    $HachimiCfgPath = Join-Path $HachimiDir "config.json"
    if (Test-Path $HachimiCfgPath) {
        $backupPath = Join-Path $HachimiDir "config.json.before_ura_pc.bak"
        if (-not (Test-Path $backupPath)) {
            Copy-Item -Path $HachimiCfgPath -Destination $backupPath
            Write-Host "Backed up config.json -> $backupPath"
        }
        $json = Get-Content -Path $HachimiCfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $entry = "hachimi\hachimi_ura_pc.dll"
        if ($json.PSObject.Properties.Name -contains "windows" -and $json.windows) {
            $libs = @()
            if ($json.windows.load_libraries) {
                $libs = @($json.windows.load_libraries)
            }
            if ($libs -notcontains $entry) {
                $libs += $entry
                $json.windows | Add-Member -NotePropertyName load_libraries -NotePropertyValue $libs -Force
                [System.IO.File]::WriteAllText($HachimiCfgPath, ($json | ConvertTo-Json -Depth 16), $utf8NoBom)
                Write-Host "Added '$entry' to windows.load_libraries in $HachimiCfgPath"
            } else {
                Write-Host "'$entry' already present in windows.load_libraries"
            }
        } else {
            $libs = @()
            if ($json.load_libraries) {
                $libs = @($json.load_libraries)
            }
            if ($libs -notcontains $entry) {
                $libs += $entry
                $json | Add-Member -NotePropertyName load_libraries -NotePropertyValue $libs -Force
                [System.IO.File]::WriteAllText($HachimiCfgPath, ($json | ConvertTo-Json -Depth 16), $utf8NoBom)
                Write-Host "Added '$entry' to load_libraries in $HachimiCfgPath"
            } else {
                Write-Host "'$entry' already present in $HachimiCfgPath"
            }
        }
    }
}
