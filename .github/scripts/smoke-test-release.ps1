param(
    [Parameter(Mandatory)]
    [string] $Archive
)

$ErrorActionPreference = 'Stop'
$tempRoot = $env:RUNNER_TEMP ?? [System.IO.Path]::GetTempPath()
$testDirectory = Join-Path $tempRoot "capstan-smoke-$([guid]::NewGuid())"
$unpacked = Join-Path $testDirectory 'unpacked'
$appData = Join-Path $testDirectory 'appdata'
$dataDirectory = Join-Path $appData 'Capstan'
Expand-Archive -LiteralPath $Archive -DestinationPath $unpacked
foreach ($file in 'capstan.exe', 'capstan.pdb') {
    if (-not (Test-Path -LiteralPath (Join-Path $unpacked $file) -PathType Leaf)) {
        throw "发布包缺少 $file"
    }
}

$marker = Join-Path $dataDirectory '.startup-guard.json'
$crashLog = Join-Path $dataDirectory 'logs/crash.log'
$app = $null
try {
    $app = Start-Process -FilePath (Join-Path $unpacked 'capstan.exe') -WorkingDirectory $unpacked `
        -Environment @{ APPDATA = $appData; CAPSTAN_SAFE_MODE = $null; CAPSTAN_DEBUG_IMPORT = $null } `
        -WindowStyle Hidden -PassThru

    # 应用启动时创建标记。主窗口打开并度过启动观察期后，应用会移除它。
    $sawStartup = $false
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    while ($timer.Elapsed.TotalSeconds -lt 60) {
        if ($app.HasExited) {
            throw "Capstan 在完成启动前退出（退出码 $($app.ExitCode)）"
        }
        if (Test-Path -LiteralPath $crashLog) {
            throw 'Capstan 启动时写入了崩溃日志'
        }
        if (Test-Path -LiteralPath $marker -PathType Leaf) {
            $sawStartup = $true
        } elseif ($sawStartup) {
            Write-Output '发布包中的 Capstan 已通过启动健康检查。'
            return
        }
        Start-Sleep -Milliseconds 250
    }
    throw '等待 Capstan 完成启动超时（60 秒）'
} catch {
    foreach ($log in (Join-Path $dataDirectory 'logs/app.log'), $crashLog) {
        if (Test-Path -LiteralPath $log -PathType Leaf) {
            Write-Output "--- $log ---"
            Get-Content -LiteralPath $log -Tail 40 -ErrorAction Continue
        }
    }
    throw
} finally {
    if ($null -ne $app) {
        if (-not $app.HasExited) {
            Stop-Process -InputObject $app -ErrorAction SilentlyContinue
            if (-not $app.WaitForExit(5000)) {
                throw "Capstan 测试进程未能退出（PID $($app.Id)）"
            }
        }
        $app.Dispose()
    }
}
