# Installs `dst`, the Destrier compiler, on Windows from the GitHub releases.
#
#     irm https://raw.githubusercontent.com/MaxDude132/destrier/main/install.ps1 | iex
#     & ([scriptblock]::Create((irm .../install.ps1))) -Nightly
#     .\install.ps1 -Version 1.1.0 -Dir C:\Tools\destrier
#
# It downloads the Windows archive, checks it against the release's
# SHA256SUMS, puts `dst.exe` (and the screen readers' library beside it) in
# %LOCALAPPDATA%\destrier\bin unless -Dir says otherwise, and adds that
# folder to the user's PATH. Programs are compiled by MinGW-w64's GCC: when
# no `gcc` is found, it says how to install one.
param(
    [string]$Version = "latest",
    [switch]$Nightly,
    [string]$Dir = (Join-Path $env:LOCALAPPDATA "destrier\bin")
)
$ErrorActionPreference = "Stop"
$repository = "MaxDude132/destrier"
$base = if ($env:DESTRIER_RELEASES_URL) { $env:DESTRIER_RELEASES_URL } else { "https://github.com/$repository/releases/download" }

if ($Nightly) {
    $tag = "nightly"
    $name = "nightly"
} elseif ($Version -eq "latest") {
    # The latest release's page address ends with its tag.
    $response = Invoke-WebRequest -Uri "https://github.com/$repository/releases/latest" -MaximumRedirection 5 -UseBasicParsing
    $tag = ($response.BaseResponse.ResponseUri.AbsoluteUri, $response.BaseResponse.RequestMessage.RequestUri.AbsoluteUri |
        Where-Object { $_ } | Select-Object -First 1) -replace '.*/releases/tag/', ''
    if (-not $tag -or $tag -match '/') {
        throw "cannot find a release of ${repository}: if none is tagged yet, install the nightly build with -Nightly"
    }
    $name = $tag.TrimStart("v")
} else {
    $name = $Version.TrimStart("v")
    $tag = "v$name"
}

$archive = "dst-$name-windows-x86_64.zip"
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("destrier-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
try {
    Write-Host "downloading $archive ($tag)"
    Invoke-WebRequest -Uri "$base/$tag/$archive" -OutFile (Join-Path $work $archive) -UseBasicParsing
    Invoke-WebRequest -Uri "$base/$tag/SHA256SUMS" -OutFile (Join-Path $work "SHA256SUMS") -UseBasicParsing
    $line = Get-Content (Join-Path $work "SHA256SUMS") | Where-Object { $_ -match [regex]::Escape($archive) + '$' }
    if (-not $line) {
        throw "SHA256SUMS of $tag does not list $archive"
    }
    $expected = ($line -split '\s+')[0].ToLower()
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $work $archive)).Hash.ToLower()
    if ($expected -ne $actual) {
        throw "$archive does not match its checksum: the download is damaged"
    }
    Expand-Archive -Path (Join-Path $work $archive) -DestinationPath $work -Force
    $folder = Join-Path $work "dst-$name-windows-x86_64"
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    Copy-Item (Join-Path $folder "dst.exe") $Dir -Force
    Get-ChildItem $folder -Filter *.dll | Copy-Item -Destination $Dir -Force
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# The folder on the user's PATH, for new terminals and this one.
$path = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not (($path -split ';') -contains $Dir)) {
    [Environment]::SetEnvironmentVariable("Path", (($path, $Dir) | Where-Object { $_ }) -join ';', "User")
    $env:Path = "$env:Path;$Dir"
    Write-Host "added $Dir to your PATH (open a new terminal to use it there)"
}
Write-Host "installed $(& (Join-Path $Dir 'dst.exe') --version) in $Dir"

if (-not (Get-Command gcc -ErrorAction SilentlyContinue)) {
    Write-Host ""
    Write-Host "dst compiles programs with MinGW-w64's GCC, which was not found. Install it with"
    Write-Host "    winget install -e --id BrechtSanders.WinLibs.POSIX.UCRT"
    Write-Host "or from MSYS2 (pacman -S mingw-w64-ucrt-x86_64-gcc), then open a new terminal."
}
