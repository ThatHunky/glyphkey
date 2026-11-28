# Builds glyphkey.exe and one MSI per language into dist\.
#
#   .\installer\build.ps1                 all languages
#   .\installer\build.ps1 -Cultures uk-UA  just one
#
# Needs the WiX 5 CLI and its UI + Util extensions:
#   dotnet tool install -g wix --version 5.0.2
#   wix extension add -g WixToolset.UI.wixext/5.0.2
#   wix extension add -g WixToolset.Util.wixext/5.0.2

param(
    [string[]]$Cultures = @('en-US', 'uk-UA', 'es-ES', 'pt-BR', 'fr-FR', 'de-DE', 'pl-PL')
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value

    cargo build --release
    if ($LASTEXITCODE) { throw "cargo build failed" }

    New-Item -ItemType Directory -Force dist | Out-Null
    foreach ($culture in $Cultures) {
        $out = "dist\Glyphkey-$version-x64-$culture.msi"
        wix build installer\Package.wxs `
            -arch x64 `
            -culture $culture `
            -loc "installer\loc\$culture.wxl" `
            -ext WixToolset.UI.wixext `
            -ext WixToolset.Util.wixext `
            -d "Version=$version" `
            -d "ProjectDir=$root\" `
            -o $out
        if ($LASTEXITCODE) { throw "wix build failed for $culture" }
        Write-Host "built $out"
    }
}
finally {
    Pop-Location
}
