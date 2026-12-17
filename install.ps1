# One-script installer for flashbrowse (Windows).
#   irm https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/install.ps1 | iex
#
# The downloaded archive is checked against the release's SHA256SUMS before it
# is unpacked. A tag published before checksums existed carries no SHA256SUMS;
# installing one of those is refused unless FLASHBROWSE_SKIP_CHECKSUM=1 is set,
# which warns that it is unverified.
param([string]$Version = "")
$ErrorActionPreference = "Stop"
$Repo = "nhrbuilds/flashbrowse"
$Asset = "flashbrowse-windows-x86_64"
$Tag = if ($Version -notmatch "^v") { "v$Version" } else { $Version }
if (-not $Version) {
  # Resolve "latest" through GitHub's redirect to /releases/tag/<tag>.
  # -L is required: without it curl does not follow the redirect, so
  # url_effective stays ".../releases/latest" and the whole URL ends up in $Tag.
  $Effective = curl.exe -fsSL -o NUL -w "%{url_effective}" "https://github.com/$Repo/releases/latest"
  if ($LASTEXITCODE -ne 0) { throw "Could not reach GitHub to resolve the latest release (curl exit $LASTEXITCODE)." }
  $Tag = $Effective -replace ".*/releases/tag/",""
}
if ($Tag -notmatch '^v[0-9][0-9A-Za-z.\-]*$') {
  throw "Could not resolve a release tag (got '$Tag'). Retry, or pin one: & ([scriptblock]::Create((irm https://raw.githubusercontent.com/$Repo/main/install.ps1))) -Version v1.0.2"
}
$Url = "https://github.com/$Repo/releases/download/$Tag/$Asset.zip"
$SumsUrl = "https://github.com/$Repo/releases/download/$Tag/SHA256SUMS"
$InstallDir = if ($env:INSTALL_DIR) { $env:INSTALL_DIR } else { "$HOME\.local\bin" }
# A staging directory unique to this run: two concurrent installs of the same
# tag must not write the same files, and a directory left behind by an earlier
# run must never be reused.
$Tmp = Join-Path $env:TEMP ("flashbrowse-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null
try {
  Write-Host "-> Downloading $Asset ($Tag) ..."
  curl.exe -fsSL $Url -o "$Tmp\$Asset.zip"
  # Native commands do not honor $ErrorActionPreference, so check curl explicitly.
  if ($LASTEXITCODE -ne 0) { throw "Download failed (curl exit $LASTEXITCODE): $Url" }

  # The digest comes from the release itself, over the same TLS connection the
  # archive came from, so it catches a truncated or corrupted download and a
  # substituted asset. It is not a signature: a compromised release account
  # could publish both files.
  if ($env:FLASHBROWSE_SKIP_CHECKSUM -eq "1") {
    Write-Warning "FLASHBROWSE_SKIP_CHECKSUM=1: installing $Asset.zip without verifying it"
  } else {
    curl.exe -fsSL $SumsUrl -o "$Tmp\SHA256SUMS"
    if ($LASTEXITCODE -ne 0) {
      throw "$Tag publishes no SHA256SUMS, so $Asset.zip cannot be verified. Pin a release that publishes one, or set FLASHBROWSE_SKIP_CHECKSUM=1 to install it unverified."
    }
    $Expected = $null
    foreach ($Line in Get-Content "$Tmp\SHA256SUMS") {
      if ($Line -match '^([0-9a-fA-F]{64})\s+\*?(\S+)$') {
        $Name = $Matches[2] -replace '^\./',''
        if ($Name -eq "$Asset.zip") {
          $Expected = $Matches[1].ToLowerInvariant()
          break
        }
      }
    }
    if (-not $Expected) {
      throw "SHA256SUMS for $Tag has no entry for $Asset.zip; refusing to install an archive it does not cover."
    }
    $Actual = (Get-FileHash "$Tmp\$Asset.zip" -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
      throw "SHA-256 mismatch for $Asset.zip: expected $Expected, got $Actual. Nothing was installed."
    }
    Write-Host "-> Verified SHA-256 $Expected"
  }

  Expand-Archive "$Tmp\$Asset.zip" -DestinationPath $Tmp -Force
  New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
  Copy-Item "$Tmp\flashbrowse.exe" "$InstallDir\flashbrowse.exe" -Force
  # Clear the "downloaded from the internet" mark so SmartScreen does not warn
  # (code signing is optional - this removes the friction for installer users).
  try { Unblock-File "$InstallDir\flashbrowse.exe" } catch {}
}
finally {
  Remove-Item -Recurse -Force $Tmp -ErrorAction SilentlyContinue
}
Write-Host "Installed: $InstallDir\flashbrowse.exe ($Tag)"
Write-Host "Add to PATH if needed:  `$env:PATH += `"$InstallDir`""
Write-Host "Then:"
Write-Host "  flashbrowse.exe setup"
Write-Host "  flashbrowse.exe setup --chrome full   # the full build, for cross-site iframes"
Write-Host "  flashbrowse.exe open https://example.com"
Write-Host "  flashbrowse.exe mcp"
