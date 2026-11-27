[CmdletBinding()]
param(
    [switch]$BuildOnly,
    [switch]$DebugBuild
)

$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $cargoArgs = @('build', '--locked', '--message-format=json-render-diagnostics')
    if (-not $DebugBuild) {
        $cargoArgs += '--release'
    }

    $executable = $null
    & cargo @cargoArgs | ForEach-Object {
        $message = ConvertFrom-Json -InputObject $_
        if ($message.reason -eq 'compiler-artifact' -and $message.target.name -eq 'simple-music-gpui' -and $message.executable) {
            $executable = $message.executable
        }
    }
    if ($LASTEXITCODE -ne 0) {
        throw "Cargo 构建失败（退出码 $LASTEXITCODE）"
    }
    if (-not $executable -or -not (Test-Path -LiteralPath $executable -PathType Leaf)) {
        throw 'Cargo 未产生播放器可执行文件'
    }

    Write-Output "Demo 已生成：$executable"
    if (-not $BuildOnly) {
        & $executable
        if ($LASTEXITCODE -ne 0) {
            throw "播放器退出（退出码 $LASTEXITCODE）"
        }
    }
} finally {
    Pop-Location
}
