#Requires -Version 7
<#
Builds the Windows installer (windows/installer/shanjie.wxs and windows/setup) in three stages, so that signing steps can sit between them
in the workflow that calls this script (ci.yml's windows-msi job and release.yml's 6-job SignPath pipeline). Signing steps themselves are not
in this script.

  build-msi.ps1 binaries -Out <dir> [-Arch x64|arm64] [-CargoTargetDir <dir>] [-Timing]
      cargo builds shanjie-tip, shanjie-host, shanjie-maintain and shanjie-installer-ca plus shanjie-settings (--lib staticlib)
      with the release identity (`release-ids`; `-Timing` adds `timing`, for the marker check only, never for a package) in
      `-CargoTargetDir` (default `<dir>\cargo`; `--target aarch64-pc-windows-msvc` when `-Arch arm64`; for `-Arch arm64`, `shanjie-tip` is built twice as
      `staticlib` for `aarch64-pc-windows-msvc` and `arm64ec-pc-windows-msvc`, snapshotted into `<dir>\arm64x\shanjie_tip_{arm64,ec}.lib`, and linked into a single-file merged ARM64X
      `shanjie_tip.dll` via `link.exe /DLL /MACHINE:ARM64X` with pure-Rust `version.res` and static CRT), then builds the
      C++/WinRT WinUI 3 settings UI via windows/settings-ui/build-winui.ps1 into <dir>\bin\shanjie-settings.exe and <dir>\winui.
      For both `-Arch x64` and `-Arch arm64`, it also builds 32-bit WOW64 shanjie-tip (`--target i686-pc-windows-msvc`, same env
      and features) into <dir>\bin\shanjie_tip32.dll.
      <dir>\bin holds all six PEs on both x64 and arm64: shanjie_tip.dll, shanjie_tip32.dll, shanjie-host.exe,
      shanjie-settings.exe, shanjie-maintain.exe, installer-ca.dll.
      SHANJIE_BUILD_ID, when the caller sets it, goes into the build hash.
      It also builds the evaluation CLI (shanjie-eval, native x64 host build in the repository's own target folder, where check-msi.ps1 finds the same binary) and with it
      <dir>\bin\lexicon-core.sjlx from data\lexicon (docs/spec/lexicon-binary.md §7) and, from that lexicon, data\lm\bigram.sjlm, kn.sjkn and classes.sjc (each checked against
      its data\*.sha256 first) and <dir>\bin\predidx-core.sjpi (docs/spec/prediction-index-binary.md §5; SJLM0002 embeds its own index, so no bigram.sjli),
      and from those and data\packs <dir>\bin\packs-default.sjpk (docs/spec/pack-layer-binary.md §6) and <dir>\bin\load-derived.sjld (docs/spec/load-derived-binary.md §5)
      (docs/spec/models.md §2.4): data, not programs, so nothing signs them.

  build-msi.ps1 arm64x-tip -Out <file.dll> -Arm64Lib <lib> -Arm64EcLib <lib> -Res <res> -Arm64Def <def> -EcDef <def>
      Links a merged ARM64X shanjie_tip.dll from prebuilt aarch64 + arm64ec staticlibs and explicit .def files; for ci.yml's
      ARM64X negative broken copies only, never for a package.

  build-msi.ps1 msi -Bin <dir> [-WinuiPayload <dir>] -Out <file.msi> [-Arch x64|arm64] [-Variant A|T] [-Source <wxs>] [-SkipValidation]
      Prints and checks the WiX version (the runner's WiX 3, at least 3.14.1), writes the generated files (CC-BY-SA-4.0-attribution.txt
      and winui-payload.wxs; the two dialog bitmaps are windows/installer/assets/*.bmp, made by gen-msi-bitmaps.py, and the icons are WiX's own) into the work folder, and runs candle (-arch $Arch) and light
      (zh-TW, -sice:ICE33 -sice:ICE43 -sice:ICE57 for the CToastActivator LocalServer32 registry row and per-machine Start Menu shortcut; plus -sice:ICE80 when -Arch arm64 because WiX 3.14
      darice.cub predates ARM64; every other ICE on, including ICE63). -WinuiPayload defaults to <Bin>\..\winui when that folder exists.
      The version is SHANJIE_VERSION and nothing else (MAJOR.MINOR.PATCH within the MSI limits 255.255.65535); without it the build fails.
      When -SkipValidation is not set, any ICE\d+ warning other than ICE61 fails the build. -Source and -SkipValidation (light -sval) are for the check's broken
      copies only (ci.yml), never for a package.

  build-msi.ps1 setup -Msi <file.msi> -Out <file.exe> [-Arch x64|arm64] [-CargoTargetDir <dir>] [-TestFail]
      Builds shanjie-setup.exe (--features release-ids; `-TestFail` adds `test-fail`, for VM Variant-T rollback testing only and strictly
      rejected by check-setup.ps1 and release.yml) with SHANJIE_EMBED_MSI pointing at -Msi, and writes the resulting executable to -Out
      (bopomola-<version>-x64-setup.exe, or bopomola-<version>-arm64-setup.exe for `-Arch arm64`, which builds with
      `--target aarch64-pc-windows-msvc`). The platform in the MSI's SummaryInformation Template must equal -Arch, or the stage fails
      before cargo runs.

Runs in PowerShell 7 on Windows with cargo, and WiX 3 under %WIX%.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)][ValidateSet('binaries', 'msi', 'setup', 'arm64x-tip')][string]$Stage,
    [Parameter(Mandatory)][string]$Out,
    [string]$Bin,
    [string]$WinuiPayload,
    [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
    [string]$CargoTargetDir,
    [string]$Msi,
    [ValidateSet('A', 'T')][string]$Variant = 'A',
    [string]$Source,
    [string]$Arm64Lib,
    [string]$Arm64EcLib,
    [string]$Res,
    [string]$Arm64Def,
    [string]$EcDef,
    [switch]$Timing,
    [switch]$TestFail,
    [switch]$SkipValidation
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe exited with $LASTEXITCODE" }
}

function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

function Get-ValidatedVersion() {
    $v = $env:SHANJIE_VERSION
    if (-not $v -or $v -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
        throw "SHANJIE_VERSION must be MAJOR.MINOR.PATCH with no leading zeros (got '$v')"
    }
    if ([int]$Matches[1] -gt 255 -or [int]$Matches[2] -gt 255 -or [int]$Matches[3] -gt 65535) {
        throw "SHANJIE_VERSION $v is beyond the MSI limits 255.255.65535"
    }
    $v
}

# The evaluation CLI cargo builds in the repository's target folder (CARGO_TARGET_DIR when set); check-msi.ps1 has the same function.
function Get-EvalCli([string]$Root) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
    Join-Path $target 'release\shanjie-eval.exe'
}

# ARM64X requires Rust >= 1.98.0 (rust-lang/rust#148799 FLS fix for #145154 x64 0xc0000096 crash).
function Assert-RustcMinVersion([version]$MinVersion) {
    $verOut = (& rustc --version) 2>&1
    if ($LASTEXITCODE -ne 0) { throw "rustc --version exited with $LASTEXITCODE" }
    $verLine = ($verOut | Out-String).Trim()
    if ($verLine -notmatch 'rustc\s+(\d+\.\d+\.\d+)') {
        throw "could not parse rustc version from '$verLine'"
    }
    $got = [version]$Matches[1]
    Write-Host "rustc: $verLine (minimum required for ARM64X: $MinVersion)"
    if ($got -lt $MinVersion) {
        throw "ARM64X build requires rustc >= $MinVersion (rust-lang/rust#148799), got $got"
    }
}

# Resolve-Arm64xToolchain (the one toolchain-eligibility test; ci.yml and release.yml preflight call the same file).
. (Join-Path $PSScriptRoot 'arm64x-toolchain.ps1')

function Write-TipDefFile([string]$Path, [string[]]$Exports) {
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add('LIBRARY shanjie_tip.dll')
    $lines.Add('EXPORTS')
    foreach ($e in $Exports) { $lines.Add("    $e") }
    [IO.File]::WriteAllText($Path, ($lines -join "`r`n") + "`r`n", [Text.ASCIIEncoding]::new())
}

function Export-TipCrateObjects([string]$LinkExe, [string]$StaticLibPath, [string]$OutDir, [string]$Prefix) {
    if (Test-Path -LiteralPath $OutDir) { Remove-Item -LiteralPath $OutDir -Recurse -Force }
    New-Item -ItemType Directory -Force $OutDir | Out-Null
    $listOut = @(& $LinkExe '/LIB' '/NOLOGO' '/LIST' $StaticLibPath)
    if ($LASTEXITCODE -ne 0) { throw "link.exe /LIB /LIST failed with $LASTEXITCODE for $StaticLibPath" }
    $members = @($listOut | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '(?i)(?:^|[\\/])shanjie_tip-[^\\/]+\.rcgu\.o$' })
    if ($members.Count -lt 1) { throw "no shanjie_tip-*.rcgu.o members found in $StaticLibPath" }
    $objs = [Collections.Generic.List[string]]::new()
    $idx = 0
    foreach ($m in $members) {
        $dst = Join-Path $OutDir ("{0}_{1:D3}.obj" -f $Prefix, $idx)
        Invoke-Checked $LinkExe @('/LIB', '/NOLOGO', "/EXTRACT:$m", "/OUT:$dst", $StaticLibPath)
        $objs.Add($dst)
        $idx++
    }
    return $objs.ToArray()
}

function Invoke-LinkArm64xTip(
    [string]$Arm64LibPath,
    [string]$Arm64EcLibPath,
    [string]$ResPath,
    [string]$Arm64DefPath,
    [string]$EcDefPath,
    [string]$OutDllPath,
    [string]$WorkDir
) {
    foreach ($req in $Arm64LibPath, $Arm64EcLibPath, $ResPath, $Arm64DefPath, $EcDefPath) {
        if (-not (Test-Path -LiteralPath $req -PathType Leaf) -or (Get-Item -LiteralPath $req).Length -le 0) {
            throw "ARM64X link input missing or empty: $req"
        }
    }
    $tc = Resolve-Arm64xToolchain
    New-Item -ItemType Directory -Force $WorkDir | Out-Null
    New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($OutDllPath)) | Out-Null
    $stagedDll = Join-Path $WorkDir 'shanjie_tip.staged.dll'
    $implib = Join-Path $WorkDir 'shanjie_tip.implib.lib'
    $mapFile = Join-Path $WorkDir 'shanjie_tip.map'
    foreach ($old in $stagedDll, $implib, $mapFile) {
        if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Force }
    }

    $arm64ObjDir = Join-Path $WorkDir 'obj-arm64'
    $ecObjDir = Join-Path $WorkDir 'obj-ec'
    $arm64Objs = @(Export-TipCrateObjects $tc.LinkExe $Arm64LibPath $arm64ObjDir 'shanjie_tip_arm64')
    $ecObjs = @(Export-TipCrateObjects $tc.LinkExe $Arm64EcLibPath $ecObjDir 'shanjie_tip_ec')
    Write-Host "Extracted $($arm64Objs.Count) aarch64 + $($ecObjs.Count) arm64ec shanjie_tip crate objects for object-first DllMain linking"

    $linkArgs = [Collections.Generic.List[string]]::new()
    foreach ($arg in @(
        '/NOLOGO', '/DLL', '/MACHINE:ARM64X',
        "/OUT:$stagedDll",
        "/IMPLIB:$implib",
        "/MAP:$mapFile",
        '/DEBUG:NONE', '/INCREMENTAL:NO',
        '/DYNAMICBASE', '/NXCOMPAT', '/HIGHENTROPYVA',
        # /OPT:REF dead-strips unreferenced std::net / ws2_32.lib COMDATs; /OPT:NOICF prevents cross-ISA folding of
        # identical AArch64 instruction sequences (e.g. trivial `ret` markers like SjMarkReleaseIds) across arm64/arm64ec CodeMap ranges.
        '/OPT:REF', '/OPT:NOICF',
        '/INCLUDE:DllMain', '/INCLUDE:#DllMain',
        '/NODEFAULTLIB:msvcrt.lib', '/NODEFAULTLIB:msvcrtd.lib',
        '/NODEFAULTLIB:vcruntime.lib', '/NODEFAULTLIB:vcruntimed.lib',
        '/NODEFAULTLIB:ucrt.lib', '/NODEFAULTLIB:ucrtd.lib',
        '/NODEFAULTLIB:libcmtd.lib', '/NODEFAULTLIB:libvcruntimed.lib', '/NODEFAULTLIB:libucrtd.lib',
        '/NODEFAULTLIB:msvcprt.lib', '/NODEFAULTLIB:msvcprtd.lib',
        '/NODEFAULTLIB:winhttp.lib', '/NODEFAULTLIB:wininet.lib', '/NODEFAULTLIB:dnsapi.lib',
        "/DEF:$EcDefPath",
        "/DEFARM64NATIVE:$Arm64DefPath",
        "/LIBPATH:$($tc.VcLibArm64)"
    )) { $linkArgs.Add($arg) }
    if ($tc.VcLibArm64Ec) { $linkArgs.Add("/LIBPATH:$($tc.VcLibArm64Ec)") }
    $linkArgs.Add("/LIBPATH:$($tc.SdkUcrtArm64)")
    $linkArgs.Add("/LIBPATH:$($tc.SdkUmArm64)")
    # Order matters (F2): pass extracted crate .obj files BEFORE any .lib archive (matching Cargo cdylib link order)
    # so DllMain / #DllMain are defined before libcmt.lib resolves _DllMainCRTStartup and never pull dll_dllmain_stub.obj.
    # ws2_32.lib satisfies unreferenced std::net symbols inside precompiled std CGU objects before /OPT:REF strips them;
    # check-msi.ps1 rejects ws2_32.dll in BOTH native ARM64 and post-DVRT EC import tables so zero network import can survive.
    foreach ($o in $arm64Objs) { $linkArgs.Add($o) }
    foreach ($o in $ecObjs) { $linkArgs.Add($o) }
    foreach ($inp in @(
        $Arm64LibPath, $Arm64EcLibPath, $ResPath,
        'libcmt.lib', 'libvcruntime.lib', 'libucrt.lib', 'softintrin.lib',
        'kernel32.lib', 'advapi32.lib', 'ntdll.lib', 'userenv.lib', 'bcrypt.lib', 'ws2_32.lib'
    )) { $linkArgs.Add($inp) }

    # Isolate LIB/LINK/_LINK_ and put the selected toolset bin dir first on PATH (so link.exe finds the matching cvtres.exe).
    $prevLib = $env:LIB; $prevLink = $env:LINK; $prevULink = $env:_LINK_; $prevPath = $env:PATH
    Remove-Item Env:LIB, Env:LINK, Env:_LINK_ -ErrorAction SilentlyContinue
    $env:PATH = "$($tc.BinDir);$prevPath"
    try {
        Invoke-Checked $tc.LinkExe ($linkArgs.ToArray())
    } finally {
        if ($null -eq $prevLib) { Remove-Item Env:LIB -ErrorAction SilentlyContinue } else { $env:LIB = $prevLib }
        if ($null -eq $prevLink) { Remove-Item Env:LINK -ErrorAction SilentlyContinue } else { $env:LINK = $prevLink }
        if ($null -eq $prevULink) { Remove-Item Env:_LINK_ -ErrorAction SilentlyContinue } else { $env:_LINK_ = $prevULink }
        $env:PATH = $prevPath
    }

    try {
        if (-not (Test-Path -LiteralPath $stagedDll -PathType Leaf) -or (Get-Item -LiteralPath $stagedDll).Length -le 0) {
            throw "link.exe did not produce non-empty $stagedDll"
        }
        if (-not (Test-Path -LiteralPath $mapFile -PathType Leaf)) {
            throw "link.exe did not produce linker map $mapFile"
        }
        $mapLines = [IO.File]::ReadAllLines($mapFile)
        $stubHits = @($mapLines | Where-Object { $_ -match '(?i)\bdll_dllmain_stub\b' })
        if ($stubHits.Count -gt 0) {
            throw "ARM64X link pulled fallback CRT dll_dllmain_stub instead of shanjie_tip DllMain: $($stubHits[0])"
        }
        $nativeDllMain = @($mapLines | Where-Object { $_ -match '^\s*[0-9A-Fa-f]+:[0-9A-Fa-f]+\s+DllMain\s+[0-9A-Fa-f]+\s+.*\bshanjie_tip_arm64_\d+\.obj\b' })
        $ecDllMain = @($mapLines | Where-Object { $_ -match '^\s*[0-9A-Fa-f]+:[0-9A-Fa-f]+\s+#DllMain\s+[0-9A-Fa-f]+\s+.*\bshanjie_tip_ec_\d+\.obj\b' })
        if ($nativeDllMain.Count -lt 1) {
            $diag = (@($mapLines | Where-Object { $_ -match 'DllMain' } | Select-Object -First 8) -join ' | ')
            throw "ARM64X linker map does not confirm native DllMain resolved from shanjie_tip_arm64_*.obj ($mapFile); seen: $diag"
        }
        if ($ecDllMain.Count -lt 1) {
            $diag = (@($mapLines | Where-Object { $_ -match 'DllMain' } | Select-Object -First 8) -join ' | ')
            throw "ARM64X linker map does not confirm ARM64EC #DllMain resolved from shanjie_tip_ec_*.obj ($mapFile); seen: $diag"
        }
        Move-Item -LiteralPath $stagedDll -Destination $OutDllPath -Force
        Write-Host "ARM64X DllMain map check OK: native='$($nativeDllMain[0].Trim())' ec='$($ecDllMain[0].Trim())'"
    } finally {
        if (Test-Path -LiteralPath $stagedDll) { Remove-Item -LiteralPath $stagedDll -Force -ErrorAction SilentlyContinue }
    }
}

if ($Stage -eq 'arm64x-tip') {
    foreach ($reqName in 'Arm64Lib', 'Arm64EcLib', 'Res', 'Arm64Def', 'EcDef') {
        if (-not (Get-Variable -Name $reqName -ValueOnly)) { throw "-$reqName is required for the arm64x-tip stage" }
    }
    Assert-RustcMinVersion ([version]'1.98.0')
    $outDll = [IO.Path]::GetFullPath($Out, (Get-Location).Path)
    $workDir = "$outDll.work"
    Invoke-LinkArm64xTip `
        -Arm64LibPath (Resolve-Path $Arm64Lib).Path `
        -Arm64EcLibPath (Resolve-Path $Arm64EcLib).Path `
        -ResPath (Resolve-Path $Res).Path `
        -Arm64DefPath (Resolve-Path $Arm64Def).Path `
        -EcDefPath (Resolve-Path $EcDef).Path `
        -OutDllPath $outDll `
        -WorkDir $workDir
    '{0}  {1}' -f (Get-Sha256 $outDll), [IO.Path]::GetFileName($outDll)
    return
}

if ($Stage -eq 'binaries') {
    $version = Get-ValidatedVersion
    if (-not $env:SHANJIE_PRODUCT_NAME) {
        [xml]$wxsXml = Get-Content -LiteralPath (Join-Path $Repo 'windows\installer\shanjie.wxs') -Raw -Encoding UTF8
        $wxsProductName = $wxsXml.Wix.Product.Name
        if (-not $wxsProductName) { throw 'windows/installer/shanjie.wxs is missing Product/@Name' }
        $env:SHANJIE_PRODUCT_NAME = $wxsProductName
    }
    $outDir = [IO.Path]::GetFullPath($Out, (Get-Location).Path)
    $cargoDir = if ($CargoTargetDir) { [IO.Path]::GetFullPath($CargoTargetDir, (Get-Location).Path) } else { Join-Path $outDir 'cargo' }
    $features = if ($Timing) { 'release-ids,timing' } else { 'release-ids' }
    Write-Host "SHANJIE_VERSION=$version SHANJIE_PRODUCT_NAME=$($env:SHANJIE_PRODUCT_NAME) SHANJIE_BUILD_ID=$($env:SHANJIE_BUILD_ID) arch=$Arch features=$features target-dir=$cargoDir"
    $binDir = Join-Path $outDir 'bin'
    New-Item -ItemType Directory -Force $binDir | Out-Null
    $cargoBase = @('build', '--release', '--locked', '--target-dir', $cargoDir)
    if ($Arch -eq 'arm64') {
        Assert-RustcMinVersion ([version]'1.98.0')
        $null = Resolve-Arm64xToolchain
        $cargoBase += @('--target', 'aarch64-pc-windows-msvc')
        Invoke-Checked 'cargo' ($cargoBase + @('-p', 'shanjie-host', '-p', 'shanjie-maintain', '-p', 'shanjie-installer-ca', '--features', $features))
        Invoke-Checked 'cargo' ($cargoBase + @('-p', 'shanjie-settings', '--lib', '--features', $features))
        # Build aarch64 + arm64ec shanjie-tip staticlibs in identical env (BUILD_HASH parity) and read pure-Rust version.res from Cargo JSON out_dir (F5).
        $arm64TipArgs = @(
            'rustc', '--release', '--locked', '--target-dir', $cargoDir,
            '--target', 'aarch64-pc-windows-msvc', '-p', 'shanjie-tip', '--lib',
            '--crate-type', 'staticlib', '--features', $features,
            '--message-format=json-render-diagnostics'
        )
        $jsonLines = & cargo @arm64TipArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo rustc (aarch64 shanjie-tip staticlib) exited with $LASTEXITCODE" }
        $tipOutDir = $null
        foreach ($line in $jsonLines) {
            if (-not $line -or -not $line.StartsWith('{')) { continue }
            $msg = $line | ConvertFrom-Json
            if ($msg.reason -eq 'build-script-executed' -and $msg.package_id -match '(^|[/#])shanjie-tip([@#]|\s|$)') {
                $tipOutDir = [string]$msg.out_dir
            }
        }
        if (-not $tipOutDir) { throw 'cargo rustc JSON output did not report build-script-executed out_dir for shanjie-tip' }
        $builtRes = Join-Path $tipOutDir 'version.res'
        if (-not (Test-Path -LiteralPath $builtRes -PathType Leaf) -or (Get-Item -LiteralPath $builtRes).Length -le 0) {
            throw "missing or empty pure-Rust version.res at $builtRes"
        }
        Invoke-Checked 'cargo' @(
            'rustc', '--release', '--locked', '--target-dir', $cargoDir,
            '--target', 'arm64ec-pc-windows-msvc', '-p', 'shanjie-tip', '--lib',
            '--crate-type', 'staticlib', '--features', $features
        )
        $arm64xWork = Join-Path $outDir 'arm64x'
        New-Item -ItemType Directory -Force $arm64xWork | Out-Null
        $savedRes = Join-Path $arm64xWork 'shanjie_tip.res'
        Copy-Item -LiteralPath $builtRes -Destination $savedRes -Force
        $tipExports = [Collections.Generic.List[string]]::new()
        foreach ($sym in 'DllGetClassObject PRIVATE', 'DllCanUnloadNow PRIVATE', 'DllRegisterServer PRIVATE', 'DllUnregisterServer PRIVATE', 'SjMarkReleaseIds') {
            $tipExports.Add($sym)
        }
        if ($Timing) { $tipExports.Add('SjMarkTiming') }
        $arm64Def = Join-Path $arm64xWork 'shanjie_tip_arm64.def'
        $ecDef = Join-Path $arm64xWork 'shanjie_tip_ec.def'
        Write-TipDefFile $arm64Def ($tipExports.ToArray())
        Write-TipDefFile $ecDef ($tipExports.ToArray())
        $arm64TipLib = Join-Path $cargoDir 'aarch64-pc-windows-msvc\release\shanjie_tip.lib'
        $arm64ecTipLib = Join-Path $cargoDir 'arm64ec-pc-windows-msvc\release\shanjie_tip.lib'
        # Snapshot both staticlibs into $arm64xWork so sharing -CargoTargetDir across A/C/timing never overwrites A's clean staticlibs.
        $savedArm64Lib = Join-Path $arm64xWork 'shanjie_tip_arm64.lib'
        $savedEcLib = Join-Path $arm64xWork 'shanjie_tip_ec.lib'
        Copy-Item -LiteralPath $arm64TipLib -Destination $savedArm64Lib -Force
        Copy-Item -LiteralPath $arm64ecTipLib -Destination $savedEcLib -Force
        $outTipDll = Join-Path $binDir 'shanjie_tip.dll'
        Invoke-LinkArm64xTip `
            -Arm64LibPath $savedArm64Lib `
            -Arm64EcLibPath $savedEcLib `
            -ResPath $savedRes `
            -Arm64DefPath $arm64Def `
            -EcDefPath $ecDef `
            -OutDllPath $outTipDll `
            -WorkDir $arm64xWork
        '{0}  {1}' -f (Get-Sha256 $outTipDll), 'shanjie_tip.dll'
        $release = Join-Path $cargoDir 'aarch64-pc-windows-msvc\release'
        $copyPairs = @(
            @('shanjie-host.exe', 'shanjie-host.exe'),
            @('shanjie-maintain.exe', 'shanjie-maintain.exe'),
            @('installer_ca.dll', 'installer-ca.dll')
        )
    } else {
        # Two cargo calls sharing --target-dir: release-ids applies to shanjie-tip, shanjie-host, shanjie-settings (--lib staticlib) and shanjie-maintain (shanjie-installer-ca always uses the release identity's table).
        Invoke-Checked 'cargo' ($cargoBase + @('-p', 'shanjie-tip', '-p', 'shanjie-host', '-p', 'shanjie-maintain', '-p', 'shanjie-installer-ca', '--features', $features))
        Invoke-Checked 'cargo' ($cargoBase + @('-p', 'shanjie-settings', '--lib', '--features', $features))
        $release = Join-Path $cargoDir 'release'
        $copyPairs = @(
            @('shanjie_tip.dll', 'shanjie_tip.dll'),
            @('shanjie-host.exe', 'shanjie-host.exe'),
            @('shanjie-maintain.exe', 'shanjie-maintain.exe'),
            @('installer_ca.dll', 'installer-ca.dll')
        )
    }
    foreach ($pair in $copyPairs) {
        Copy-Item -LiteralPath (Join-Path $release $pair[0]) -Destination (Join-Path $binDir $pair[1]) -Force
        '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir $pair[1])), $pair[1]
    }
    # Assert no linker/debug side-artifacts leaked into binDir (F4).
    $leakedBinFiles = @(Get-ChildItem -LiteralPath $binDir -File | Where-Object { $_.Extension -match '^\.(lib|exp|pdb|ilk|map)$' })
    if ($leakedBinFiles.Count -gt 0) {
        throw "forbidden linker/debug artifact(s) in ${binDir}: $(($leakedBinFiles | ForEach-Object Name) -join ', ')"
    }
    # Build 32-bit WOW64 TSF DLL for both x64 and arm64 in the same environment (SHANJIE_VERSION, SHANJIE_PRODUCT_NAME,
    # SHANJIE_BUILD_ID, features) so its BUILD_HASH matches 64-bit shanjie_tip.dll and shanjie-host.exe.
    Invoke-Checked 'cargo' @('build', '--release', '--locked', '--target-dir', $cargoDir, '--target', 'i686-pc-windows-msvc', '-p', 'shanjie-tip', '--features', $features)
    Copy-Item -LiteralPath (Join-Path $cargoDir 'i686-pc-windows-msvc\release\shanjie_tip.dll') -Destination (Join-Path $binDir 'shanjie_tip32.dll') -Force
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'shanjie_tip32.dll')), 'shanjie_tip32.dll'
    $winuiDir = Join-Path $outDir 'winui'
    $buildWinuiScript = Join-Path $Repo 'windows\settings-ui\build-winui.ps1'
    & $buildWinuiScript -Arch $Arch -RustLibDir $release -OutExeDir $binDir -OutPayloadDir $winuiDir -Version $version -ReleaseIds -Timing:$Timing
    $settingsExe = Join-Path $binDir 'shanjie-settings.exe'
    if (-not (Test-Path -LiteralPath $settingsExe -PathType Leaf)) {
        throw "build-winui.ps1 did not produce $settingsExe"
    }
    $winuiCoreDll = Join-Path $winuiDir 'Microsoft.UI.Xaml.dll'
    if (-not (Test-Path -LiteralPath $winuiCoreDll -PathType Leaf) -or (Get-Item -LiteralPath $winuiCoreDll).Length -le 0) {
        throw "build-winui.ps1 did not produce non-empty $winuiCoreDll"
    }
    $winuiAppPri = Join-Path $winuiDir 'shanjie-settings.pri'
    if (-not (Test-Path -LiteralPath $winuiAppPri -PathType Leaf) -or (Get-Item -LiteralPath $winuiAppPri).Length -le 0) {
        throw "build-winui.ps1 did not produce non-empty $winuiAppPri"
    }
    '{0}  {1}' -f (Get-Sha256 $settingsExe), 'shanjie-settings.exe'
    # The precompiled always-on lexicon (docs/spec/lexicon-binary.md §7), built by the same code as the engine's text route; check-msi.ps1 rebuilds it to compare.
    Invoke-Checked 'cargo' @('build', '--release', '--locked', '--manifest-path', (Join-Path $Repo 'Cargo.toml'), '-p', 'cli', '--bin', 'shanjie-eval')
    Invoke-Checked (Get-EvalCli $Repo) @('lexbin', 'build', '--lexicon', (Join-Path $Repo 'data\lexicon'), '--out', (Join-Path $binDir 'lexicon-core.sjlx'))
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'lexicon-core.sjlx')), 'lexicon-core.sjlx'
    # The sorted binary image of data\lexicon\english.tsv (docs/spec/english-mixed.md §1.2); english.tsv stays installed for src_size checks.
    Invoke-Checked (Get-EvalCli $Repo) @('engauto', 'build', '--lexicon', (Join-Path $Repo 'data\lexicon'), '--out', (Join-Path $binDir 'english-auto.sjea'))
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'english-auto.sjea')), 'english-auto.sjea'
    # The prediction index of that lexicon (docs/spec/prediction-index-binary.md §5), bound to the .sjlx just built, to data\lm\bigram.sjlm and to the two side files
    # beside it (kn.sjkn, classes.sjc), so the three are checked against their recorded hashes first (a missing or wrong one stops the build: an index bound to another
    # model is refused at load time on the user's machine, and a package without the file silently builds the index at run time). `predidx build` reads a folder holding the lexicon texts and the .sjlx: data\lexicon copied
    # beside the .sjlx (the repository's data\lexicon must not hold one, the engine would map it). check-msi.ps1 rebuilds the file to compare.
    $bigram = Join-Path $Repo 'data\lm\bigram.sjlm'
    foreach ($model in 'bigram.sjlm', 'kn.sjkn', 'classes.sjc') {
        $modelPath = Join-Path $Repo "data\lm\$model"
        if (-not (Test-Path -LiteralPath $modelPath -PathType Leaf)) { throw "data\lm\$model is missing (scripts/fetch-models.sh)" }
        $modelWant = ([IO.File]::ReadAllText((Join-Path $Repo "data\$model.sha256")).Trim() -split '\s+')[0].ToLowerInvariant()
        if ((Get-Sha256 $modelPath) -ne $modelWant) { throw "data\lm\$model does not match data\$model.sha256" }
    }
    $predSrc = Join-Path $outDir 'predidx-src'
    if (Test-Path -LiteralPath $predSrc) { Remove-Item -LiteralPath $predSrc -Recurse -Force }
    Copy-Item -LiteralPath (Join-Path $Repo 'data\lexicon') -Destination $predSrc -Recurse
    Copy-Item -LiteralPath (Join-Path $binDir 'lexicon-core.sjlx') -Destination $predSrc -Force
    Invoke-Checked (Get-EvalCli $Repo) @('predidx', 'build', '--lexicon', $predSrc, '--lm', $bigram, '--out', (Join-Path $binDir 'predidx-core.sjpi'))
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'predidx-core.sjpi')), 'predidx-core.sjpi'
    # The layer of the packs that are on by default (docs/spec/pack-layer-binary.md §6), bound to the two files just built, to data\packs, demote.tsv and the model.
    # An engine that cannot use it builds the same layer from the pack files without a word, so check-msi.ps1 rebuilds it to compare and loads it.
    Copy-Item -LiteralPath (Join-Path $binDir 'predidx-core.sjpi') -Destination $predSrc -Force
    Invoke-Checked (Get-EvalCli $Repo) @('packimg', 'build', '--lexicon', $predSrc, '--packs', (Join-Path $Repo 'data\packs'), '--lm', $bigram, '--out', (Join-Path $binDir 'packs-default.sjpk'))
    # The reading table of that lexicon and the checks of the word-boost tables (docs/spec/load-derived-binary.md §5). Without it every start of the host reads the 32 MB
    # of bopomola-data.txt three times and nothing says so, so check-msi.ps1 rebuilds it to compare and loads it.
    Invoke-Checked (Get-EvalCli $Repo) @('loadderived', 'build', '--lexicon', $predSrc, '--packs', (Join-Path $Repo 'data\packs'), '--out', (Join-Path $binDir 'load-derived.sjld'))
    Remove-Item -LiteralPath $predSrc -Recurse -Force
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'packs-default.sjpk')), 'packs-default.sjpk'
    '{0}  {1}' -f (Get-Sha256 (Join-Path $binDir 'load-derived.sjld')), 'load-derived.sjld'
    return
}

# The platform half of an MSI's SummaryInformation Template (PID_TEMPLATE, "x64;1028" or "Arm64;1028"), read through the Windows Installer COM object
# (the same way check-msi.ps1 does).
function Get-MsiPlatform([string]$Path) {
    $installer = $null; $db = $null; $summary = $null
    try {
        $installer = New-Object -ComObject WindowsInstaller.Installer
        $db = $installer.GetType().InvokeMember('OpenDatabase', [Reflection.BindingFlags]::InvokeMethod, $null, $installer, [object[]]@([string]$Path, [int]0))
        $summary = $db.GetType().InvokeMember('SummaryInformation', [Reflection.BindingFlags]::GetProperty, $null, $db, [object[]]@([int]0))
        $tpl = [string]$summary.GetType().InvokeMember('Property', [Reflection.BindingFlags]::GetProperty, $null, $summary, [object[]]@([int]7))
        ($tpl -split ';', 2)[0].Trim()
    } finally {
        foreach ($o in $summary, $db, $installer) {
            if ($null -ne $o -and [Runtime.InteropServices.Marshal]::IsComObject($o)) { $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) }
        }
    }
}

if ($Stage -eq 'setup') {
    if (-not $Msi) { throw '-Msi is required for the setup stage' }
    $msiPath = (Resolve-Path $Msi).Path
    $wantPlatform = if ($Arch -eq 'arm64') { 'Arm64' } else { 'x64' }
    $gotPlatform = Get-MsiPlatform $msiPath
    if ($gotPlatform -ine $wantPlatform) {
        throw "input MSI $msiPath is built for '$gotPlatform' but -Arch $Arch needs '$wantPlatform'"
    }
    $msiItem = Get-Item -LiteralPath $msiPath
    if ($msiItem.Length -le 0 -or $msiItem.Length -gt 268435456) {
        throw "embedded MSI size $($msiItem.Length) is out of range (1..268435456)"
    }
    $magic = [byte[]]::new(8)
    $fs = [IO.File]::OpenRead($msiPath)
    try { $read = $fs.Read($magic, 0, 8) } finally { $fs.Dispose() }
    $wantMagic = [byte[]]@(0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1)
    if ($read -ne 8 -or ([BitConverter]::ToString($magic) -cne [BitConverter]::ToString($wantMagic))) {
        throw "input MSI $msiPath does not begin with OLE2 magic D0-CF-11-E0-A1-B1-1A-E1"
    }
    $version = Get-ValidatedVersion
    $setupOut = [IO.Path]::GetFullPath($Out, (Get-Location).Path)
    New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($setupOut)) | Out-Null
    $work = "$setupOut.work"
    $cargoDir = if ($CargoTargetDir) { [IO.Path]::GetFullPath($CargoTargetDir, (Get-Location).Path) } else { Join-Path $work 'cargo' }
    New-Item -ItemType Directory -Force $cargoDir | Out-Null
    $features = if ($TestFail) { 'release-ids,test-fail' } else { 'release-ids' }
    $cargoArgs = @('build', '--release', '--locked', '--target-dir', $cargoDir)
    if ($Arch -eq 'arm64') { $cargoArgs += @('--target', 'aarch64-pc-windows-msvc') }
    $cargoArgs += @('-p', 'shanjie-setup', '--features', $features)
    Write-Host "SHANJIE_VERSION=$version SHANJIE_EMBED_MSI=$msiPath arch=$Arch features=$features target-dir=$cargoDir"
    $prevEmbed = $env:SHANJIE_EMBED_MSI
    $env:SHANJIE_EMBED_MSI = $msiPath
    try {
        Invoke-Checked 'cargo' $cargoArgs
    } finally {
        if ($null -eq $prevEmbed) {
            Remove-Item Env:SHANJIE_EMBED_MSI -ErrorAction SilentlyContinue
        } else {
            $env:SHANJIE_EMBED_MSI = $prevEmbed
        }
    }
    $built = if ($Arch -eq 'arm64') { Join-Path $cargoDir 'aarch64-pc-windows-msvc\release\shanjie-setup.exe' } else { Join-Path $cargoDir 'release\shanjie-setup.exe' }
    Copy-Item -LiteralPath $built -Destination $setupOut -Force
    Write-Host ('{0}  {1}  (embedded MSI {2})' -f (Get-Sha256 $setupOut), [IO.Path]::GetFileName($setupOut), (Get-Sha256 $msiPath))
    return
}

# ---- msi ----
if (-not $Bin) { throw '-Bin is required for the msi stage' }
$binDir = (Resolve-Path $Bin).Path
$requiredBin = @('shanjie_tip.dll', 'shanjie_tip32.dll', 'shanjie-host.exe', 'shanjie-settings.exe', 'shanjie-maintain.exe', 'installer-ca.dll', 'lexicon-core.sjlx', 'english-auto.sjea', 'predidx-core.sjpi', 'packs-default.sjpk', 'load-derived.sjld')
foreach ($f in $requiredBin) {
    if (-not (Test-Path -LiteralPath (Join-Path $binDir $f) -PathType Leaf)) { throw "missing $f in $binDir" }
}
if (-not $WinuiPayload) {
    $defaultWinui = Join-Path (Split-Path -Parent $binDir) 'winui'
    if (Test-Path -LiteralPath $defaultWinui -PathType Container) {
        $WinuiPayload = $defaultWinui
    } else {
        throw "-WinuiPayload is required (or expected at $defaultWinui)"
    }
}
if (-not (Test-Path -LiteralPath $WinuiPayload -PathType Container)) {
    throw "WinUI payload directory does not exist: $WinuiPayload"
}
$winuiPayloadDir = (Resolve-Path $WinuiPayload).Path
$winuiCore = Join-Path $winuiPayloadDir 'Microsoft.UI.Xaml.dll'
if (-not (Test-Path -LiteralPath $winuiCore -PathType Leaf) -or (Get-Item -LiteralPath $winuiCore).Length -le 0) {
    throw "missing or empty Microsoft.UI.Xaml.dll in $winuiPayloadDir"
}
if (-not $Source) { $Source = Join-Path $Repo 'windows\installer\shanjie.wxs' }
$Source = (Resolve-Path $Source).Path

$version = Get-ValidatedVersion

if (-not $env:WIX) { throw 'WIX is not set (the runner image sets it to the WiX 3 folder)' }
$wixBin = Join-Path $env:WIX 'bin'
$candle = Join-Path $wixBin 'candle.exe'
$light = Join-Path $wixBin 'light.exe'
$wixVersion = [version](Get-Item -LiteralPath $candle).VersionInfo.FileVersion
Write-Host "WiX: $candle file version $wixVersion"
if ($wixVersion -lt [version]'3.14.1') { throw "WiX $wixVersion is older than 3.14.1" }

$msi = [IO.Path]::GetFullPath($Out, (Get-Location).Path)
New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($msi)) | Out-Null
$work = "$msi.work"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
$gen = Join-Path $work 'gen'
New-Item -ItemType Directory -Force $gen | Out-Null

# ---- CC-BY-SA-4.0-attribution.txt: the text of scripts/cc-by-sa-4.0-attribution.txt.in (one copy of it, scripts/attribution.sh), plus the Rust crates linked into the Windows binaries ----
# The lines before the template's notice marker, then the notice, then all paragraphs after the marker (Windows ships all 9 packs and chewing-symbols.dat).
$template = [IO.File]::ReadAllLines((Join-Path $Repo 'scripts\cc-by-sa-4.0-attribution.txt.in'))
$marker = '@name-suggestion-index-BSD-3-Clause.txt@'
$marks = @(0..($template.Count - 1) | Where-Object { $template[$_] -ceq $marker })
if ($marks.Count -ne 1) { throw "cc-by-sa-4.0-attribution.txt.in: expected one line '$marker', found $($marks.Count)" }
if ($marks[0] -lt 1) { throw 'cc-by-sa-4.0-attribution.txt.in: no text before the notice marker' }
if ($marks[0] + 1 -ge $template.Count) { throw 'cc-by-sa-4.0-attribution.txt.in: no text after the notice marker' }
$chewingMarks = @(($marks[0] + 1)..($template.Count - 1) | Where-Object { $template[$_] -cmatch '^chewing-symbols\.dat:' })
if ($chewingMarks.Count -ne 1) { throw "cc-by-sa-4.0-attribution.txt.in: expected one line matching '^chewing-symbols\\.dat:' after the notice marker, found $($chewingMarks.Count)" }
$body = [Collections.Generic.List[string]]::new()
foreach ($line in $template[0..($marks[0] - 1)]) {
    $body.Add($line)
    if ($line.EndsWith('Details: data.md.')) {
        $body.Add('')
        $body.Add("The Windows programs (shanjie_tip.dll, shanjie_tip32.dll, shanjie-host.exe, shanjie-maintain.exe) and the installer's installer-ca.dll statically link the Rust standard")
        $body.Add('library and the Rust crates windows, windows-core and windows-sys with the other windows-* crates they use, each under the')
        $body.Add('MIT license or the Apache License 2.0. shanjie-settings.exe is built with C++/WinRT and the Windows App SDK (WinUI 3, modular self-contained)')
        $body.Add('and statically links the Rust settings backend (using the same Rust standard library and windows-* crates).')
    }
}
if (@($body | Where-Object { $_.EndsWith('Details: data.md.') }).Count -ne 1) { throw 'cc-by-sa-4.0-attribution.txt.in: expected one line ending "Details: data.md."' }
$nsiNotice = ([IO.File]::ReadAllText((Join-Path $Repo 'LICENSES\name-suggestion-index-BSD-3-Clause.txt')) -replace "`r`n", "`n").TrimEnd("`n")
$tailLines = @($template[($marks[0] + 1)..($template.Count - 1)])
$tailText = (($tailLines -join "`n").TrimEnd("`n"))
$attribution = ($body -join "`n") + "`n" + $nsiNotice + "`n" + $tailText + "`n"
# The Windows package ships all nine packs (including meme, medical, legal, astro, and acgmeme, whose filenames and CC BY-SA 4.0 paragraphs stay intact),
# english.tsv (English typing is on on Windows), and chewing-symbols.dat (symbol menu, CC BY 4.0). Assert all stay intact and unshipped items are absent.
$memeBlock = [regex]'(?m)^packs/meme-add\.tsv: .*\n(?:  .*\n)*'
if ($memeBlock.Matches($attribution).Count -ne 1) { throw 'the attribution text must retain exactly one packs/meme-add.tsv paragraph' }
$medicalBlock = [regex]'(?m)^packs/medical-add\.tsv, packs/medical-boost\.tsv, packs/medical-sources\.tsv and packs/medical\.json: .*\n(?:  .*\n?)*'
if ($medicalBlock.Matches($attribution).Count -ne 1) { throw 'the attribution text must retain exactly one packs/medical-add.tsv paragraph' }
$legalBlock = [regex]'(?m)^packs/legal-add\.tsv, packs/legal-boost\.tsv, packs/legal-sources\.tsv and packs/legal\.json: .*\n(?:  .*\n?)*'
if ($legalBlock.Matches($attribution).Count -ne 1) { throw 'the attribution text must retain exactly one packs/legal-add.tsv paragraph' }
$astroBlock = [regex]'(?m)^packs/astro-add\.tsv, packs/astro-boost\.tsv, packs/astro-sources\.tsv and packs/astro\.json: .*\n(?:  .*\n?)*'
if ($astroBlock.Matches($attribution).Count -ne 1) { throw 'the attribution text must retain exactly one packs/astro-add.tsv paragraph' }
$acgmemeBlock = [regex]'(?m)^packs/acgmeme-add\.tsv and packs/acgmeme\.json: .*\n(?:  .*\n?)*'
$acgmemeMatches = $acgmemeBlock.Matches($attribution)
if ($acgmemeMatches.Count -ne 1) { throw 'the attribution text must retain exactly one packs/acgmeme-add.tsv paragraph' }
foreach ($credit in 'miyago9267/mygo-searcher', '@miyago9267') {
    if ($acgmemeMatches[0].Value -notmatch [regex]::Escape($credit)) { throw "the packs/acgmeme-add.tsv paragraph does not credit $credit" }
}
$chewingBlock = [regex]'(?m)^chewing-symbols\.dat: .*\n(?:  .*\n?)*'
$chewingBlockMatches = $chewingBlock.Matches($attribution)
if ($chewingBlockMatches.Count -ne 1) { throw 'the attribution text must retain exactly one chewing-symbols.dat paragraph' }
foreach ($req in 'libchewing-data', 'CC BY 4.0', 'libchewing-data-CC-BY-4.0.txt') {
    if ($chewingBlockMatches[0].Value -notmatch [regex]::Escape($req)) { throw "the chewing-symbols.dat paragraph does not contain $req" }
}
foreach ($name in 'packs/meme-add.tsv', 'packs/meme-sources.tsv', 'packs/meme.json', 'packs/medical-add.tsv', 'packs/medical-boost.tsv', 'packs/medical-sources.tsv', 'packs/medical.json', 'packs/legal-add.tsv', 'packs/legal-boost.tsv', 'packs/legal-sources.tsv', 'packs/legal.json', 'packs/astro-add.tsv', 'packs/astro-boost.tsv', 'packs/astro-sources.tsv', 'packs/astro.json', 'packs/acgmeme-add.tsv', 'packs/acgmeme.json', 'english.tsv', 'chewing-symbols.dat') {
    if ($attribution -notmatch [regex]::Escape($name)) { throw "the attribution text does not name $name, which the Windows package ships" }
}
if ($attribution -match 'Sparkle') { throw 'the attribution text names Sparkle, which the Windows package does not ship' }
[IO.File]::WriteAllText((Join-Path $gen 'CC-BY-SA-4.0-attribution.txt'), $attribution, [Text.UTF8Encoding]::new($false))

# ---- winui-payload.wxs (deterministic WiX 3.14 fragment for modular self-contained WinUI 3 payload) ----
$winuiRootPrefixLen = $winuiPayloadDir.TrimEnd('\', '/').Length + 1
$winuiFiles = @(Get-ChildItem -LiteralPath $winuiPayloadDir -Recurse -File -Force | ForEach-Object {
    $rel = ($_.FullName.Substring($winuiRootPrefixLen) -replace '/', '\')
    [pscustomobject]@{ Rel = $rel; Full = $_.FullName }
} | Sort-Object { $_.Rel.ToLowerInvariant() }, { $_.Rel })
if ($winuiFiles.Count -eq 0) { throw "WinUI payload directory has no files: $winuiPayloadDir" }
foreach ($wf in $winuiFiles) {
    $rl = $wf.Rel.ToLowerInvariant()
    if ($rl -in @('shanjie-settings.exe', 'shanjie_tip.dll', 'shanjie_tip32.dll', 'shanjie-host.exe', 'shanjie-maintain.exe', 'license') -or
        $rl.StartsWith('data\') -or $rl.StartsWith('licenses\')) {
        throw "WinUI payload must not contain core package file '$($wf.Rel)'"
    }
}

$sha256 = [Security.Cryptography.SHA256]::Create()
$usedWixIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
function New-WixId([string]$Prefix, [string]$RelPath) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($RelPath.ToLowerInvariant())
    $hashBytes = $sha256.ComputeHash($bytes)
    $hex = ([BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant().Substring(0, 12)
    $san = ($RelPath -replace '[^A-Za-z0-9_.]', '_')
    if ($san.Length -gt 40) { $san = $san.Substring(0, 40) }
    $id = "${Prefix}_${san}_${hex}"
    if (-not $usedWixIds.Add($id)) { throw "WiX Id collision for '$RelPath': $id" }
    $id
}

$winuiWxs = Join-Path $work 'winui-payload.wxs'
try {
    $dirChildren = @{ '' = [Collections.Generic.List[string]]::new() }
    $dirIdMap = @{ '' = 'InstallDir' }
    $dirNameMap = @{}
    foreach ($wf in $winuiFiles) {
        $relDir = Split-Path -Parent $wf.Rel
        if (-not $relDir) { continue }
        $cur = ''
        foreach ($seg in ($relDir -split '\\')) {
            $next = if ($cur) { "$cur\$seg" } else { $seg }
            if (-not $dirIdMap.ContainsKey($next)) {
                $dirIdMap[$next] = New-WixId 'DWinUI' $next
                $dirNameMap[$next] = $seg
                $dirChildren[$next] = [Collections.Generic.List[string]]::new()
                $dirChildren[$cur].Add($next)
            }
            $cur = $next
        }
    }

    $wxsLines = [Collections.Generic.List[string]]::new()
    $wxsLines.Add('<?xml version="1.0" encoding="UTF-8"?>')
    $wxsLines.Add('<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi">')
    $wxsLines.Add('  <Fragment>')
    if ($dirChildren[''].Count -gt 0) {
        $wxsLines.Add('    <DirectoryRef Id="InstallDir">')
        function Write-WinuiDirTree([string]$Key, [int]$Depth) {
            if ($dirChildren[$Key].Count -eq 0) { return }
            foreach ($child in @($dirChildren[$Key] | Sort-Object { $_.ToLowerInvariant() }, { $_ })) {
                $indent = '  ' * $Depth
                $eid = [Security.SecurityElement]::Escape($dirIdMap[$child])
                $ename = [Security.SecurityElement]::Escape($dirNameMap[$child])
                if ($dirChildren[$child].Count -eq 0) {
                    $wxsLines.Add("$indent<Directory Id=`"$eid`" Name=`"$ename`" />")
                } else {
                    $wxsLines.Add("$indent<Directory Id=`"$eid`" Name=`"$ename`">")
                    Write-WinuiDirTree $child ($Depth + 1)
                    $wxsLines.Add("$indent</Directory>")
                }
            }
        }
        Write-WinuiDirTree '' 3
        $wxsLines.Add('    </DirectoryRef>')
    }
    $wxsLines.Add('    <ComponentGroup Id="WinUIPayload">')
    foreach ($wf in $winuiFiles) {
        $relDir = Split-Path -Parent $wf.Rel
        $parentDirId = if ($relDir) { $dirIdMap[$relDir] } else { 'InstallDir' }
        $cid = [Security.SecurityElement]::Escape((New-WixId 'CWinUI' $wf.Rel))
        $fid = [Security.SecurityElement]::Escape((New-WixId 'FWinUI' $wf.Rel))
        $did = [Security.SecurityElement]::Escape($parentDirId)
        $src = [Security.SecurityElement]::Escape($wf.Full)
        $wxsLines.Add("      <Component Id=`"$cid`" Directory=`"$did`" Guid=`"*`" Win64=`"yes`">")
        $wxsLines.Add("        <File Id=`"$fid`" Source=`"$src`" KeyPath=`"yes`" />")
        $wxsLines.Add('      </Component>')
    }
    $wxsLines.Add('    </ComponentGroup>')
    $wxsLines.Add('  </Fragment>')
    $wxsLines.Add('</Wix>')
    [IO.File]::WriteAllText($winuiWxs, ($wxsLines -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
} finally {
    $sha256.Dispose()
}

# ---- candle and light ----
$ext = @('-ext', 'WixUIExtension')
$wixobj = Join-Path $work 'shanjie.wixobj'
$winuiObj = Join-Path $work 'winui-payload.wixobj'
Invoke-Checked $candle (@('-nologo', '-arch', $Arch) + $ext + @("-dVariant=$Variant", "-dVersion=$version", "-dRepo=$Repo", "-dBin=$binDir", "-dGen=$gen", '-out', $wixobj, $Source))
Invoke-Checked $candle (@('-nologo', '-arch', $Arch) + $ext + @('-out', $winuiObj, $winuiWxs))
# WiX 3.14 darice.cub classifies ProgramMenuFolder as a per-user directory regardless of InstallScope="perMachine", so a per-machine
# non-advertised Start Menu shortcut with zero HKCU registry rows triggers ICE43 and ICE57; and CToastActivator registers its
# HKLM\SOFTWARE\Classes\CLSID\{...}\LocalServer32 row via RegistryValue (not the advertised Class table), triggering ICE33.
# Suppress only those three (never -sval on shipping builds); check-msi.ps1 enforces the closed-world Directory/Component/Shortcut/
# ShortcutProperty/Registry/Package/Property backstop.
# On -Arch arm64, WiX 3.14 darice.cub also triggers ICE80 because it predates ARM64 packages when checking 64-bit components and ProgramFiles64Folder;
# suppress ICE80 only for arm64 (ICE63 and all other ICEs stay fatal), and check-msi.ps1 verifies MSI SummaryInformation PID_TEMPLATE, Win64="yes" and PE AA64 headers.
$lightArgs = @('-nologo') + $ext + @('-cultures:zh-TW', '-sice:ICE33', '-sice:ICE43', '-sice:ICE57')
if ($Arch -eq 'arm64') { $lightArgs += '-sice:ICE80' }
if ($SkipValidation) { $lightArgs += '-sval' }
$lightOut = & $light @($lightArgs + @('-out', $msi, $wixobj, $winuiObj)) 2>&1
$lightRc = $LASTEXITCODE
$lightOut | ForEach-Object { Write-Host $_ }
if ($lightRc -ne 0) { throw "light exited with $lightRc" }
# ICE61 (same-version upgrade) is the only expected ICE warning. Fail on any other ICE\d+ warning (e.g. ICE63/ICE64/ICE69/ICE91).
if (-not $SkipValidation) {
    $lightText = $lightOut | Out-String
    $badIces = @([regex]::Matches($lightText, '\bICE(?!61\b)\d+\b') | ForEach-Object { $_.Value } | Sort-Object -Unique)
    if ($badIces.Count -gt 0) { throw "light reported unexpected ICE warning(s): $($badIces -join ', ')" }
}
Write-Host ('{0}  {1}  (Variant {2}, arch {3}, version {4})' -f (Get-Sha256 $msi), [IO.Path]::GetFileName($msi), $Variant, $Arch, $version)
