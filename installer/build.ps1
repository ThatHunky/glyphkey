# Builds glyphkey.exe and ONE multilingual MSI: dist\Glyphkey-<version>-x64.msi
#
# How it works: the installer is compiled once per language (English is the base), the difference
# between each language and English is saved as a language transform, and the transforms are
# embedded in the base MSI under their language id. The MSI's summary lists all those ids, so
# Windows Installer applies the one matching the Windows display language (English otherwise).
# To force a language:  msiexec /i Glyphkey-<version>-x64.msi TRANSFORMS=:1058
#
# Needs the WiX 5 CLI and its UI + Util extensions:
#   dotnet tool install -g wix --version 5.0.2
#   wix extension add -g WixToolset.UI.wixext/5.0.2
#   wix extension add -g WixToolset.Util.wixext/5.0.2

#Requires -Version 7

$ErrorActionPreference = 'Stop'
$base = 'en-US'
$cultures = @('en-US', 'uk-UA', 'es-ES', 'pt-BR', 'fr-FR', 'de-DE', 'pl-PL')
# Windows Installer matches the exact Windows display language, so each translation is also
# embedded under its common regional variants (otherwise Spanish (Mexico) would get English).
$variants = @{
    'es-ES' = @('es-ES_tradnl', 'es-MX', 'es-US', 'es-AR', 'es-CO', 'es-CL', 'es-PE', 'es-VE', 'es-419')
    'pt-BR' = @('pt-PT')
    'fr-FR' = @('fr-BE', 'fr-CA', 'fr-CH', 'fr-LU')
    'de-DE' = @('de-AT', 'de-CH', 'de-LU', 'de-LI')
}

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
    # One ProductCode for every language build, or a transform would turn it into another product.
    $productCode = [guid]::NewGuid().ToString('B').ToUpper()

    cargo build --release
    if ($LASTEXITCODE) { throw "cargo build failed" }

    $work = Join-Path $root 'target\installer'
    New-Item -ItemType Directory -Force $work, dist | Out-Null
    # Old installers left in dist\ would get uploaded with the next release.
    Get-ChildItem dist -File -Include 'Glyphkey-*.msi', 'Glyphkey-*.wixpdb', 'SHA256SUMS.txt' -Recurse |
        ForEach-Object { $_.Delete() }

    foreach ($culture in $cultures) {
        wix build installer\Package.wxs `
            -arch x64 `
            -culture $culture `
            -loc "installer\loc\$culture.wxl" `
            -ext WixToolset.UI.wixext `
            -ext WixToolset.Util.wixext `
            -d "Version=$version" `
            -d "ProductCode=$productCode" `
            -d "ProjectDir=$root\" `
            -o "$work\$culture.msi"
        if ($LASTEXITCODE) { throw "wix build failed for $culture" }
    }

    $out = Join-Path $root "dist\Glyphkey-$version-x64.msi"
    Copy-Item "$work\$base.msi" $out -Force

    # Windows Installer's COM API (needs PowerShell 7; Windows PowerShell 5.1 can't call it directly).
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $lcids = @()
    $baseDb = $installer.OpenDatabase($out, 1)  # 1 = transact
    foreach ($culture in $cultures) {
        $lcid = [Globalization.CultureInfo]::new($culture).LCID
        $lcids += $lcid
        if ($culture -eq $base) { continue }
        $alsoFor = @($variants[$culture] | Where-Object { $_ } | ForEach-Object { [Globalization.CultureInfo]::new($_).LCID })

        # The transform: what turns the English MSI into this language's MSI.
        $mst = "$work\$culture.mst"
        $langDb = $installer.OpenDatabase("$work\$culture.msi", 0)  # 0 = read-only
        [void]$langDb.GenerateTransform($baseDb, $mst)
        # 32 = allow the code page to change: English is Western (1252), but Ukrainian needs Cyrillic
        # (1251) and Polish Central European (1250). Windows applies embedded transforms with these
        # flags, so without it the Ukrainian and Polish installers would fail to start.
        [void]$langDb.CreateTransformSummaryInfo($baseDb, $mst, 32, 0)
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($langDb)

        # Embed it as a sub-storage named after each language id it serves.
        foreach ($id in @($lcid) + $alsoFor) {
            $view = $baseDb.OpenView('SELECT `Name`, `Data` FROM `_Storages`')
            $record = $installer.CreateRecord(2)
            $record.StringData(1) = "$id"
            $record.SetStream(2, $mst)
            $view.Execute()
            $view.Modify(3, $record)  # 3 = assign (insert or replace)
            $view.Close()
        }
        $lcids += $alsoFor
    }
    # Summary "Template" = platform;languages. Listing them all is what enables the automatic pick.
    $summary = $baseDb.SummaryInformation(1)  # 1 = properties it may change
    $summary.Property(7) = "x64;$($lcids -join ',')"
    $summary.Persist()
    $baseDb.Commit()
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($summary)
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($baseDb)

    Write-Host "built $out ($($cultures -join ', '))"
}
finally {
    Pop-Location
}
