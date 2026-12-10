$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$version = '0.7.10'
$patch = Join-Path $root "vendor/dioxus-cli-$version-windows.patch"
$patchId = (Get-FileHash -LiteralPath $patch -Algorithm SHA256).Hash.Substring(0, 12)
$cache = Join-Path $root "target/capstan-dx/$version-$patchId"
$cli = Join-Path $cache 'build/debug/dx.exe'

Push-Location -LiteralPath $root
try {
    if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
        New-Item -ItemType Directory -Path $cache -Force | Out-Null
        $archiveName = "dioxus-cli-$version.crate"
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        $archive = Get-ChildItem -Path (Join-Path $cargoHome "registry/cache/*/$archiveName") -ErrorAction SilentlyContinue |
            Select-Object -First 1 -ExpandProperty FullName
        if (-not $archive) {
            $archive = Join-Path $cache $archiveName
            Invoke-WebRequest -Uri "https://static.crates.io/crates/dioxus-cli/$archiveName" -OutFile $archive
        }

        $expected = '1FCB6578719380A2094F115BBBDE340C59B65D2BF1987B8DDBBB9834DB6716E6'
        if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) {
            throw "Dioxus CLI $version 的源码包校验失败。"
        }

        tar -xf $archive -C $cache
        if ($LASTEXITCODE -ne 0) { throw '解包 Dioxus CLI 失败。' }
        $source = Join-Path $cache "dioxus-cli-$version"
        git -C $source apply --no-index $patch
        if ($LASTEXITCODE -ne 0) { throw '应用 Windows 热补丁工具修正失败。' }

        cargo rustc --locked --manifest-path (Join-Path $source 'Cargo.toml') `
            --target-dir (Join-Path $cache 'build') --config 'profile.dev.debug=0' `
            --features disable-telemetry --bin dx -- '-Clink-arg=/STACK:16777216'
        if ($LASTEXITCODE -ne 0) { throw '编译 Dioxus CLI 失败。' }
    }

    & $cli serve -p capstan-app --bin capstan --platform windows --windows-subsystem CONSOLE `
        --hot-patch --features hot-reload @args
    $exitCode = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $exitCode
