# Builds the release exe and the installer: dist\iNotch-Setup-<version>.exe and its .sha256.
# Needs Rust, the Visual C++ build tools, Python 3 and Inno Setup 6.7 or later
# (winget install JRSoftware.InnoSetup).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 not found. Install it with: winget install JRSoftware.InnoSetup' }

# The committed licence texts must match what is linked into the exe.
python installer\notices.py --check
if ($LASTEXITCODE -ne 0) { throw 'licence check failed (see above)' }

# Keeps the folders and user name of this PC out of the exe. When several
# prefixes match a path, the last one wins: the most specific ones come last.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
$flags = @(
    '-Ctarget-feature=+crt-static',
    # Only the file name of the .pdb, not its folder.
    '-Clink-arg=/PDBALTPATH:%_PDB%',
    "--remap-path-prefix=$env:USERPROFILE=user",
    "--remap-path-prefix=$rustupHome=rustup",
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$root=inotch"
)
$old = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $old
}

# The standard library's own notices, from the toolchain that built the exe.
$sysroot = (rustc --print sysroot)
Copy-Item "$sysroot\share\doc\rust\COPYRIGHT-library.html" target\release\RUST-LIBRARY-NOTICES.html -Force

# Fails if a shipped file names this PC: as ASCII or UTF-16, in either slash style.
function Test-Shipped([string]$Path) {
    $latin = [Text.Encoding]::GetEncoding(28591)
    $text = $latin.GetString([IO.File]::ReadAllBytes((Resolve-Path $Path)))
    $words = @($env:USERPROFILE, $root, "\$env:USERNAME\", "/$env:USERNAME/")
    $words += $words | ForEach-Object { $_.Replace('\', '/') }
    foreach ($word in ($words | Select-Object -Unique)) {
        $wide = $latin.GetString([Text.Encoding]::Unicode.GetBytes($word))
        foreach ($needle in $word, $wide) {
            $at = $text.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase)
            if ($at -ge 0) {
                $from = [Math]::Max(0, $at - 40)
                $near = $text.Substring($from, [Math]::Min(160, $text.Length - $from)) -replace '[^\x20-\x7e]', ''
                throw "$Path names this PC (matched '$word'): $near"
            }
        }
    }
}
foreach ($file in 'target\release\inotch.exe', 'target\release\RUST-LIBRARY-NOTICES.html',
    'installer\inotch.ico', 'LICENSE', 'THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_LICENSES.txt') {
    Test-Shipped $file
}
# The C runtime is linked in: a PC without the Visual C++ redistributable must work.
$exe = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes("$root\target\release\inotch.exe"))
if ($exe -match '(?i)vcruntime\d+\.dll|msvcp\d+\.dll') { throw "inotch.exe needs $($Matches[0])" }

& $iscc /Q "/DAppVersion=$version" installer\iNotch.iss
if ($LASTEXITCODE -ne 0) { throw 'ISCC failed' }

$setup = "iNotch-Setup-$version.exe"
$hash = (Get-FileHash "dist\$setup" -Algorithm SHA256).Hash.ToLowerInvariant()
# The format sha256sum reads.
[IO.File]::WriteAllText("$root\dist\$setup.sha256", "$hash  $setup`n")
Get-Item "dist\$setup" | Select-Object Name, Length
"SHA-256: $hash"
