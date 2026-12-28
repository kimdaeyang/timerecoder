param(
    [switch]$Publish,
    [string]$FfmpegPath = "",
    [string]$Notes = ""
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $cargoToml = Get-Content -Raw -Encoding UTF8 "Cargo.toml"
    if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw "Cargo.toml에서 version을 찾지 못했습니다."
    }
    $version = $Matches[1]
    if ($cargoToml -match '(?s)\[\[bin\]\].*?name\s*=\s*"([^"]+)"') {
        $binName = $Matches[1]
    } else {
        $binName = "녹음톡"
    }
    $tag = "v$version"
    $target = "x86_64-pc-windows-msvc"
    $exeName = "$binName.exe"

    Write-Host "빌드 중: $exeName ($tag)..."
    cargo build --release --locked --target $target
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build가 실패했습니다."
    }

    $builtExe = Join-Path $repoRoot "target\$target\release\$exeName"
    if (-not (Test-Path $builtExe)) {
        throw "빌드 결과 파일을 찾을 수 없습니다: $builtExe"
    }

    $distDir = Join-Path $repoRoot "dist"
    $stageDir = Join-Path $distDir $tag
    if (Test-Path $stageDir) {
        Remove-Item -Recurse -Force $stageDir
    }
    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

    $distExe = Join-Path $distDir $exeName
    Copy-Item -Path $builtExe -Destination $distExe -Force
    Copy-Item -Path $builtExe -Destination (Join-Path $stageDir $exeName) -Force

    if ($FfmpegPath -and (Test-Path $FfmpegPath)) {
        Copy-Item -Path $FfmpegPath -Destination (Join-Path $stageDir "ffmpeg.exe") -Force
    }

    $zipName = "timerecoder-$tag-windows-x64.zip"
    $zipPath = Join-Path $distDir $zipName
    if (Test-Path $zipPath) {
        Remove-Item -Force $zipPath
    }
    Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath

    Write-Host "배포 파일 생성 완료:"
    Write-Host "  - $distExe"
    Write-Host "  - $zipPath"

    if ($Publish) {
        if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
            throw "GitHub CLI(gh)를 찾을 수 없습니다."
        }
        $legacyExe = Join-Path $distDir "timerecoder.exe"
        Copy-Item -Path $builtExe -Destination $legacyExe -Force
        $assets = @($zipPath, "$distExe#$exeName", $legacyExe)

        $ghArgs = @("release", "create", $tag, "--title", "녹음 톡 $tag")
        if ($Notes) {
            $ghArgs += @("--notes", $Notes)
        } else {
            $ghArgs += "--generate-notes"
        }
        $ghArgs += $assets

        Write-Host "GitHub Release 배포 중: $tag..."
        & gh @ghArgs
        if ($LASTEXITCODE -ne 0) {
            throw "gh release create가 실패했습니다."
        }
    }
}
finally {
    Pop-Location
}