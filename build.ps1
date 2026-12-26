$ErrorActionPreference = 'Stop'

function Invoke-BuildTool($File) {
    & $File @args
    if ($LASTEXITCODE -ne 0) { throw "$File exited with code $LASTEXITCODE" }
}

$savedEnvironment = @{}
function Set-BuildEnv($Name, $Value) {
    if (-not $savedEnvironment.ContainsKey($Name)) {
        $savedEnvironment[$Name] = [Environment]::GetEnvironmentVariable($Name)
    }
    [Environment]::SetEnvironmentVariable($Name, $Value)
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-LfFile($Path, $Content) {
    [IO.File]::WriteAllText($Path, $Content.Replace("`r`n", "`n"), $utf8)
}

$targets = @{
    arm64 = @{ Rust = 'aarch64-unknown-linux-musl'; Zig = 'aarch64-linux-musl'; Cpu = ''; CMake = 'aarch64' }
    armv7 = @{ Rust = 'armv7-unknown-linux-musleabihf'; Zig = 'arm-linux-musleabihf'; Cpu = 'cortex_a7'; CMake = 'armv7' }
    # Yandex Station 1 (Android 6, API 23): built by the Android NDK, zig is not used.
    'android-arm64' = @{ Rust = 'aarch64-linux-android' }
}
$arches = if ($env:STATION_ARCHES) { $env:STATION_ARCHES.Trim() -split '\s+' } else { 'arm64', 'armv7' }
foreach ($arch in $arches) {
    if ($arch -cnotin $targets.Keys) {
        throw "Unknown Station architecture: $arch"
    }
}
$version = if ($env:VERSION) { $env:VERSION -creplace '^v' } else { 'dev' }
$repo = if ($env:REPO) { $env:REPO } else { 'newfpv/YaJarvis' }
$needZig = [bool]($arches | Where-Object { $_ -cne 'android-arm64' })
$needAndroid = $arches -contains 'android-arm64'
if ($needZig) {
    $zigName = if ($env:ZIG) { $env:ZIG } else { 'zig' }
    $zig = (Get-Command $zigName -CommandType Application | Select-Object -First 1).Source
}
foreach ($name in 'cargo', 'cmake', 'ninja', 'python', 'tar.exe') {
    $null = Get-Command $name -CommandType Application
}
if ($needAndroid) {
    if (-not $env:ANDROID_NDK_HOME) { throw 'ANDROID_NDK_HOME (Android NDK r25 or newer) is required for android-arm64' }
    $ndkBin = Get-ChildItem -LiteralPath (Join-Path $env:ANDROID_NDK_HOME 'toolchains/llvm/prebuilt') -Directory | Select-Object -First 1
    $ndkBin = Join-Path $ndkBin.FullName 'bin'
    # The NDK ships clang wrappers as .cmd on Windows and as plain scripts elsewhere.
    $ndkClang = foreach ($suffix in '.cmd', '.exe', '') {
        $candidate = Join-Path $ndkBin "aarch64-linux-android23-clang$suffix"
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { $candidate; break }
    }
    if (-not $ndkClang) { throw "NDK clang not found in $ndkBin" }
    $ndkAr = foreach ($suffix in '.exe', '') {
        $candidate = Join-Path $ndkBin "llvm-ar$suffix"
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { $candidate; break }
    }
}

$workspace = Join-Path $PSScriptRoot 'jarvis'
$out = Join-Path $PSScriptRoot 'build/release'
$tools = Join-Path $PSScriptRoot 'build/station-build'
$targetDir = $env:CARGO_TARGET_DIR
if (-not $targetDir) { $targetDir = Join-Path $workspace 'target' }
if (-not [IO.Path]::IsPathRooted($targetDir)) { $targetDir = Join-Path $workspace $targetDir }
$coreOnly = $env:STATION_CORE_ONLY -eq '1'

Push-Location -LiteralPath $PSScriptRoot
try {
    if ($needZig) { Set-BuildEnv ZIG $zig }
    Set-BuildEnv JARVIS_VERSION $version
    Set-BuildEnv JARVIS_REPO $repo
    if (-not $env:JARVIS_CATALOG_REF -and (Test-Path -LiteralPath '.git') -and (git branch --show-current) -eq 'prebeta') {
        Set-BuildEnv JARVIS_CATALOG_REF 'prebeta'
    }
    if (-not $env:JARVIS_UI) {
        Invoke-BuildTool npm.cmd run build:panel
    }
    if ($arches -contains 'armv7' -and -not $coreOnly -and -not $env:LIBCLANG_PATH) {
        $llvmBin = Join-Path $env:ProgramFiles 'LLVM/bin'
        if (Test-Path -LiteralPath (Join-Path $llvmBin 'libclang.dll') -PathType Leaf) {
            Set-BuildEnv LIBCLANG_PATH $llvmBin
        }
    }
    $null = New-Item -ItemType Directory -Force -Path $out, $tools

    if ($needZig) {
        # Preserve arguments such as -IC:/path, which PowerShell -File interprets as parameters.
        Write-LfFile (Join-Path $tools 'zig.py') @'
import os
import subprocess
import sys

tool, *args = sys.argv[1:]
command = [os.environ["ZIG"], tool]
if tool == "cc":
    command.extend(["-target", os.environ["JARVIS_ZIG_TARGET"]])
    cpu = os.environ.get("JARVIS_ZIG_CPU")
    if cpu:
        command.append(f"-mcpu={cpu}")
    # cc-rs passes a Clang target triple. Use the equivalent Zig target above.
    args = [arg for arg in args if not arg.startswith("--target=")]
sys.exit(subprocess.call(command + args))
'@
        $cc = Join-Path $tools 'cc.cmd'
        $ar = Join-Path $tools 'ar.cmd'
        [IO.File]::WriteAllLines($cc, @('@echo off', 'python "%~dp0zig.py" cc %*'), $utf8)
        [IO.File]::WriteAllLines($ar, @('@echo off', 'python "%~dp0zig.py" ar %*'), $utf8)

        $armhf = '-target', 'arm-linux-gnueabihf.2.30', '-mcpu=cortex_a7'
        Invoke-BuildTool $zig cc @armhf -shared -fPIC -O2 -s '-Wl,--version-script=station/vqe_tap.map' -o (Join-Path $tools 'vqe_tap-armhf.so') station/vqe_tap.c -ldl
        Invoke-BuildTool $zig cc -target aarch64-linux-gnu.2.30 -shared -fPIC -O2 -s '-Wl,--version-script=station/vqe_tap.map' -o (Join-Path $tools 'vqe_tap-arm64.so') station/vqe_tap.c -ldl
        Set-BuildEnv JARVIS_TAP_ARMHF_PATH (Join-Path $tools 'vqe_tap-armhf.so')
        Set-BuildEnv JARVIS_TAP_ARM64_PATH (Join-Path $tools 'vqe_tap-arm64.so')
        Invoke-BuildTool $zig cc @armhf -O2 -s -o (Join-Path $tools 'spotcmd') station/spotcmd.c -ldl
        $spotcmdArm64 = Join-Path $tools 'spotcmd-arm64'
        Invoke-BuildTool $zig cc -target aarch64-linux-gnu.2.30 -O2 -s -o $spotcmdArm64 station/spotcmd.c -ldl
        if ($arches -contains 'arm64' -and (rustc --print target-libdir --target armv7-unknown-linux-gnueabihf | Test-Path)) {
            $rnnt = Join-Path $tools 'rnnt-midi'
            $linker = Join-Path $tools 'rnnt-link.cmd'
            Write-LfFile $linker '@python station/rnnt_link.py %*'
            Invoke-BuildTool rustc --edition 2021 --target armv7-unknown-linux-gnueabihf -C "linker=$linker" -C opt-level=3 -C panic=abort -C strip=symbols station/rnnt.rs -o $rnnt
            Set-BuildEnv JARVIS_RNNT_PATH $rnnt
        }
        Set-BuildEnv JARVIS_SPOTCMD_ARM64_PATH $spotcmdArm64
        Set-BuildEnv JARVIS_SPOTCMD_ARMHF_PATH (Join-Path $tools 'spotcmd')
        # jarvis-vqe (микрофон без Алисы) встраивается в jarvisd и обновляется на колонке при запуске
        $vqeArm64 = Join-Path $tools 'jarvis-vqe-arm64'
        $vqeArmhf = Join-Path $tools 'jarvis-vqe-armhf'
        Invoke-BuildTool $zig cc -target aarch64-linux-gnu.2.30 -O2 -s '-Wl,--disable-new-dtags,-rpath,/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib' -o $vqeArm64 station/jarvis_vqe.c -ldl -lm
        Invoke-BuildTool $zig cc @armhf -O2 -s '-Wl,--disable-new-dtags,-rpath,/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib' -o $vqeArmhf station/jarvis_vqe.c -ldl -lm
        $bioArm64 = Join-Path $tools 'jarvis-bio-arm64'
        $bioArmhf = Join-Path $tools 'jarvis-bio-armhf'
        Invoke-BuildTool $zig cc -target aarch64-linux-gnu.2.30 -O2 -s '-Wl,--disable-new-dtags,-rpath,/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib' -o $bioArm64 station/jarvis_bio.c -ldl -lm
        Invoke-BuildTool $zig cc @armhf -O2 -s '-Wl,--disable-new-dtags,-rpath,/system/vendor/quasar/libs:/system/vendor/quasar/lib:/system/vendor/lib' -o $bioArmhf station/jarvis_bio.c -ldl -lm
        Set-BuildEnv JARVIS_BIO_ARM64_PATH $bioArm64
        Set-BuildEnv JARVIS_BIO_ARMHF_PATH $bioArmhf
        Set-BuildEnv JARVIS_VQE_ARM64_PATH $vqeArm64
        Set-BuildEnv JARVIS_VQE_ARMHF_PATH $vqeArmhf
        Invoke-BuildTool $zig cc -target arm-linux-gnueabihf.2.17 -Os -s -o (Join-Path $tools 'mini1-pcm') station/mini1-pcm.c -ldl
        Set-BuildEnv JARVIS_MINI1_PCM_PATH (Join-Path $tools 'mini1-pcm')
    }

    $builds = @()
    $coreAssets = @()
    foreach ($arch in $arches) {
        $target = $targets[$arch]
        $key = $target.Rust.Replace('-', '_')
        if ($arch -eq 'android-arm64') {
            Set-BuildEnv "CC_$key" $ndkClang
            Set-BuildEnv "AR_$key" $ndkAr
            Set-BuildEnv ('CARGO_TARGET_' + $key.ToUpperInvariant() + '_LINKER') $ndkClang
            Set-BuildEnv "CMAKE_GENERATOR_$key" 'Ninja'
            Set-BuildEnv ANDROID_NDK_ROOT $env:ANDROID_NDK_HOME
            Set-BuildEnv ANDROID_PLATFORM 'android-23'
            Set-BuildEnv LIBOPUS_ANDROID_PLATFORM 'android-23'
            # rquickjs (YouTube plugin) has no prebuilt Android bindings: bindgen needs libclang and the NDK headers.
            $sysroot = (Join-Path (Split-Path $ndkBin -Parent) 'sysroot').Replace('\', '/')
            Set-BuildEnv "BINDGEN_EXTRA_CLANG_ARGS_$key" "--sysroot=`"$sysroot`""
        } else {
            Set-BuildEnv JARVIS_ZIG_TARGET $target.Zig
            Set-BuildEnv JARVIS_ZIG_CPU $target.Cpu
            Set-BuildEnv JARVIS_CMAKE_CPU $target.CMake
            Set-BuildEnv JARVIS_CMAKE_CC ($cc.Replace('\', '/'))
            Set-BuildEnv JARVIS_CMAKE_AR ($ar.Replace('\', '/'))
            Set-BuildEnv "CC_$key" $cc
            Set-BuildEnv "AR_$key" $ar
            Set-BuildEnv "CMAKE_TOOLCHAIN_FILE_$key" ((Join-Path $PSScriptRoot 'scripts/aarch64-musl.cmake').Replace('\', '/'))
            Set-BuildEnv "CMAKE_GENERATOR_$key" 'Ninja'
            if ($arch -eq 'armv7') {
                $probe = Join-Path $tools 'include-probe.c'
                Write-LfFile $probe ''
                $includeOutput = & {
                    # Zig prints the include list to stderr even on success.
                    $ErrorActionPreference = 'Continue'
                    & $cc -E -v -x c $probe 2>&1
                }
                if ($LASTEXITCODE -ne 0) { throw ($includeOutput -join "`n") }
                $includes = [regex]::Match(($includeOutput -join "`n"), '(?s)#include <\.\.\.> search starts here:\s*(.*?)End of search list\.').Groups[1].Value.Trim()
                if (-not $includes) { throw 'Could not find Zig include directories for ARMv7 bindgen' }
                $flags = foreach ($path in ($includes -split '\r?\n')) {
                    # Zig can print paths relative to the repository root. Cargo runs bindgen elsewhere.
                    $includeDir = (Resolve-Path -LiteralPath $path.Trim()).Path
                    '-isystem "' + $includeDir.Replace('\', '/') + '"'
                }
                Set-BuildEnv "BINDGEN_EXTRA_CLANG_ARGS_$key" ("-nostdinc " + ($flags -join ' '))
            }
        }

        $cargoArgs = 'build', '--locked', '--release', '--target', $target.Rust
        Push-Location -LiteralPath $workspace
        try {
            Invoke-BuildTool cargo @cargoArgs -p jarvis
            Invoke-BuildTool cargo @cargoArgs -p jarvis-station
        } finally {
            Pop-Location
        }
        $release = Join-Path $targetDir "$($target.Rust)/release"
        $stage = Join-Path $tools $arch
        $null = New-Item -ItemType Directory -Force -Path $stage
        $core = Join-Path $release 'jarvis'
        Copy-Item -LiteralPath $core -Destination (Join-Path $stage 'jarvisd') -Force
        Copy-Item -LiteralPath (Join-Path $release 'jarvis-supervisor') -Destination $stage -Force
        if ($arch -eq 'android-arm64') {
            # No ALSA, glibc or init.d on Android: the microphone hook, a speaker helper (OpenSL ES, shipped as
            # mini1-pcm, the name the core looks for) and an empty "android" marker for jarvisd.sh.
            [IO.File]::WriteAllBytes((Join-Path $stage 'android'), [byte[]]@())
            Invoke-BuildTool $ndkClang -shared -fPIC -O2 -s '-Wl,--version-script=station/vqe_tap.map' -o (Join-Path $stage 'vqe_tap-arm64.so') station/vqe_tap.c -ldl
            Invoke-BuildTool $ndkClang -O2 -s -o (Join-Path $stage 'mini1-pcm') station/android-pcm.c -lOpenSLES
            $stageNames = 'android', 'jarvisd', 'jarvis-supervisor', 'vqe_tap-arm64.so', 'mini1-pcm', 'wake.bin', 'oww.bin', 'wake_oww.bin', 'jarvisd.sh'
        } else {
            $helpers = 'vqe_tap-armhf.so', 'vqe_tap-arm64.so', 'spotcmd', 'mini1-pcm',
                'jarvis-vqe-armhf', 'jarvis-vqe-arm64', 'jarvis-bio-armhf', 'jarvis-bio-arm64'
            foreach ($name in $helpers) {
                Copy-Item -LiteralPath (Join-Path $tools $name) -Destination $stage -Force
            }
            $stageNames = $helpers + @('jarvisd', 'jarvis-supervisor', 'wake.bin', 'oww.bin', 'wake_oww.bin', 'jarvisd.sh', 'S98jarvisd')
        }
        foreach ($name in 'wake.bin', 'oww.bin', 'wake_oww.bin') {
            Copy-Item -LiteralPath (Join-Path $PSScriptRoot "models/$name") -Destination $stage -Force
        }
        foreach ($name in ($stageNames | Where-Object { $_ -in 'jarvisd.sh', 'S98jarvisd' })) {
            Write-LfFile (Join-Path $stage $name) ([IO.File]::ReadAllText((Join-Path $PSScriptRoot "station/$name")))
        }
        $packageFiles = foreach ($name in $stageNames) {
            Join-Path $stage $name
        }
        Compress-Archive -LiteralPath $packageFiles -DestinationPath (Join-Path $out "station-$arch.zip") -Force
        Copy-Item -LiteralPath $core -Destination (Join-Path $out "jarvisd-$arch") -Force
        $coreAssets += "jarvisd-$arch"
        $builds += @{ arch = $arch; asset = "jarvisd-$arch"; modules = @(); bytes = (Get-Item -LiteralPath $core).Length }
    }

    $manifest = @{ version = $version; builds = $builds } | ConvertTo-Json -Depth 4 -Compress
    Write-LfFile (Join-Path $out 'rust-builds.json') "$manifest`n"
    foreach ($name in 'install.sh', 'install.ps1') {
        $content = [IO.File]::ReadAllText((Join-Path $PSScriptRoot "installer/$name"))
        Write-LfFile (Join-Path $out $name) ($content.Replace('__REPO__', $repo))
    }
    Invoke-BuildTool tar.exe -czf (Join-Path $out 'THIRD_PARTY_NOTICES.tar.gz') LICENSE LICENSES THIRD_PARTY.md CREDITS.md
    # Официальные плагины выпускаются в своих репозиториях (newfpv/yajarvis-plugin-<id>).
    $assets = @(
        Get-ChildItem -LiteralPath $out -Filter 'station-*.zip' -File | Sort-Object Name | Select-Object -ExpandProperty Name
        $coreAssets
        Get-ChildItem -LiteralPath $out -Filter 'install.*' -File | Sort-Object Name | Select-Object -ExpandProperty Name
        'rust-builds.json', 'THIRD_PARTY_NOTICES.tar.gz'
    )
    $sums = foreach ($name in $assets) {
        $hash = Get-FileHash -LiteralPath (Join-Path $out $name) -Algorithm SHA256
        "$($hash.Hash.ToLowerInvariant())  $name"
    }
    Write-LfFile (Join-Path $out 'SHA256SUMS') (($sums -join "`n") + "`n")
} finally {
    foreach ($name in $savedEnvironment.Keys) {
        if ($null -eq $savedEnvironment[$name]) {
            Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
        } else {
            [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name])
        }
    }
    Pop-Location
}
