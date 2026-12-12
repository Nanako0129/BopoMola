#Requires -Version 7
# Shared by build-msi.ps1 (the ARM64X link), ci.yml's windows-msi preflight and release.yml's build-windows preflight, so the
# MSVC/SDK eligibility test lives in one place. Dot-source it; it defines Resolve-Arm64xToolchain and runs nothing.
# Resolves one matched MSVC toolset (link.exe + cvtres.exe + arm64/arm64ec static CRT)
# and one matched Windows 10/11 SDK version (ucrt\arm64 + um\arm64 including softintrin.lib), sorted by numeric [version] descending.
function Resolve-Arm64xToolchain() {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
        throw "vswhere.exe not found at '$vswhere'"
    }
    $vsInst = @(& $vswhere -latest -products '*' -property installationPath | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) | Select-Object -First 1
    if ($LASTEXITCODE -ne 0 -or -not $vsInst) {
        throw 'vswhere.exe did not return a Visual Studio installationPath'
    }
    $msvcRoot = Join-Path ([string]$vsInst).Trim() 'VC\Tools\MSVC'
    if (-not (Test-Path -LiteralPath $msvcRoot -PathType Container)) {
        throw "MSVC toolset root not found at '$msvcRoot'"
    }
    $vcDirs = @(Get-ChildItem -LiteralPath $msvcRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending)
    $pickedVc = $null
    foreach ($d in $vcDirs) {
        $req = @(
            (Join-Path $d.FullName 'bin\Hostx64\x64\link.exe'),
            (Join-Path $d.FullName 'bin\Hostx64\x64\cvtres.exe'),
            (Join-Path $d.FullName 'lib\arm64\libcmt.lib'),
            (Join-Path $d.FullName 'lib\arm64\libvcruntime.lib')
        )
        if (@($req | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) }).Count -eq 0) {
            $pickedVc = $d
            break
        }
    }
    if (-not $pickedVc) {
        throw "no single MSVC toolset under '$msvcRoot' provides link.exe, cvtres.exe, lib\arm64\libcmt.lib and libvcruntime.lib"
    }

    $sdkRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
    if (-not (Test-Path -LiteralPath $sdkRoot -PathType Container)) {
        throw "Windows SDK Lib root not found at '$sdkRoot'"
    }
    $sdkDirs = @(Get-ChildItem -LiteralPath $sdkRoot -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending)
    $pickedSdk = $null
    foreach ($d in $sdkDirs) {
        if ((Test-Path -LiteralPath (Join-Path $d.FullName 'ucrt\arm64\libucrt.lib') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $d.FullName 'um\arm64\kernel32.lib') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $d.FullName 'um\arm64\softintrin.lib') -PathType Leaf)) {
            $pickedSdk = $d
            break
        }
    }
    if (-not $pickedSdk) {
        throw "no single Windows SDK under '$sdkRoot' provides ucrt\arm64\libucrt.lib, um\arm64\kernel32.lib and um\arm64\softintrin.lib"
    }

    $vcLibArm64Ec = Join-Path $pickedVc.FullName 'lib\arm64ec'
    $hasArm64EcLibDir = (Test-Path -LiteralPath $vcLibArm64Ec -PathType Container)
    Write-Host "ARM64X toolchain: MSVC=$($pickedVc.Name) ($($pickedVc.FullName)) SDK=$($pickedSdk.Name) ($($pickedSdk.FullName)) arm64ecLibDir=$hasArm64EcLibDir"
    [pscustomobject]@{
        MsvcVersion  = $pickedVc.Name
        SdkVersion   = $pickedSdk.Name
        BinDir       = Join-Path $pickedVc.FullName 'bin\Hostx64\x64'
        LinkExe      = Join-Path $pickedVc.FullName 'bin\Hostx64\x64\link.exe'
        VcLibArm64   = Join-Path $pickedVc.FullName 'lib\arm64'
        VcLibArm64Ec = if ($hasArm64EcLibDir) { $vcLibArm64Ec } else { $null }
        SdkUcrtArm64 = Join-Path $pickedSdk.FullName 'ucrt\arm64'
        SdkUmArm64   = Join-Path $pickedSdk.FullName 'um\arm64'
    }
}
