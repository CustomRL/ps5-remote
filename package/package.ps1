# Builds the zip to share: dist\PS5-Remote.zip. From the repo root, after committing:
#   powershell -ExecutionPolicy Bypass -File package\package.ps1
# The binaries link the C runtime statically (no Visual C++ redistributable
# needed) and carry no paths from this PC. The source goes in too, as the AGPL
# asks, minus STATUS.md (the developer's notes).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
if (git status --porcelain) { throw 'Commit first: the source in the zip must match the build.' }

# Crates downloaded under the project, not the user profile: C code (Opus) keeps
# its source paths in the binary, and remap-path-prefix only reaches Rust code.
$env:CARGO_HOME = "$root\target\package\cargo-home"
# One flag per entry (separated by 0x1f), so paths with spaces survive.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-Ctarget-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$root=.",
    # Only the .pdb's file name in the .exe, not its folder.
    '-Clink-arg=/PDBALTPATH:%_PDB%'
) -join [char]0x1f
# Its own target folder, so the usual build isn't rebuilt with these flags.
cargo build --release --target-dir target\package
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$out = 'dist\PS5 Remote'
if (Test-Path dist) { Remove-Item -Recurse -Force dist }
New-Item -ItemType Directory $out | Out-Null
Copy-Item target\package\release\ps5-remote-app.exe "$out\PS5 Remote.exe"
Copy-Item target\package\release\ps5-remote.exe, package\README.txt, LICENSE $out
# A tree, not a commit: the zip then carries no commit ID.
git archive --format=zip -o "$out\source.zip" 'HEAD^{tree}' -- . ':!STATUS.md'
Compress-Archive "$out\*" dist\PS5-Remote.zip
Write-Output "Built $root\dist\PS5-Remote.zip"
