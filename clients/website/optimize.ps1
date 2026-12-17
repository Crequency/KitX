param(
    [Parameter(Mandatory = $true)]
    [string]$AssetBase
)

$ErrorActionPreference = 'Stop'

if (-not $AssetBase.EndsWith('/')) {
    throw "AssetBase must end with '/' (required by flutter_web_optimizer)."
}

# Optional post-build step. It rewrites files under build/web in place
# (hashes/splits resources and points references at AssetBase).
# It does not upload, commit, or push. Run `flutter build web` first,
# and make sure AssetBase is the asset root of the target deployment.
flutter pub run flutter_web_optimizer optimize --asset-base $AssetBase
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
