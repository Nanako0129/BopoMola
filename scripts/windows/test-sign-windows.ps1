#Requires -Version 7
<#
Offline PowerShell 7 AST + behavioral security regression suite for scripts/windows/sign-windows.ps1
and .github/workflows/release.yml pwsh steps (WIN-CODESIGN-1).
#>
[CmdletBinding()]
param(
    [switch]$AstOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..' '..')).Path
$SignScript = Join-Path $PSScriptRoot 'sign-windows.ps1'
$TestScript = $PSCommandPath
$ReleaseYml = Join-Path $Repo '.github' 'workflows' 'release.yml'

$script:passed = 0
$script:failed = 0

function Assert-True {
    param(
        [Parameter(Mandatory)][bool]$Condition,
        [Parameter(Mandatory)][string]$Message
    )
    if ($Condition) {
        $script:passed++
    } else {
        $script:failed++
        Write-Host "FAIL: $Message"
    }
}

function Assert-Throws {
    param(
        [Parameter(Mandatory)][scriptblock]$Action,
        [Parameter(Mandatory)][string]$Pattern,
        [Parameter(Mandatory)][string]$Message
    )
    $threw = $false
    $errMsg = ''
    try {
        & $Action
    } catch {
        $threw = $true
        $errMsg = $_.Exception.Message
    }
    if ($threw -and ($errMsg -match $Pattern)) {
        $script:passed++
    } elseif (-not $threw) {
        $script:failed++
        Write-Host "FAIL: $Message (did not throw)"
    } else {
        $script:failed++
        Write-Host "FAIL: $Message (threw '$errMsg', expected match '$Pattern')"
    }
}

# ---- 1. PowerShell 7 AST parse checks ----
Write-Host '=== 1. PowerShell 7 AST parse checks ==='
foreach ($scriptPath in @($SignScript, $TestScript)) {
    $tokens = $null
    $parseErrors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$parseErrors)
    $errList = @($parseErrors | Where-Object { $null -ne $_ })
    Assert-True ($errList.Count -eq 0) "AST parse $([IO.Path]::GetFileName($scriptPath)) has 0 errors (got $($errList.Count): $($errList -join '; '))"
}

# Extract every pwsh run: block from .github/workflows/release.yml and AST-parse each block.
function Get-ReleasePwshRunBlocks {
    param([Parameter(Mandatory)][string]$YmlPath)
    $lines = [IO.File]::ReadAllLines($YmlPath)
    $blocks = [Collections.Generic.List[pscustomobject]]::new()
    $curJob = ''
    $jobDefaultShell = ''
    $inDefaults = $false
    $inDefaultsRun = $false
    $stepName = ''
    $stepShell = ''

    $i = 0
    while ($i -lt $lines.Count) {
        $line = $lines[$i]
        if ($line -cmatch '^  ([A-Za-z0-9_-]+):\s*$') {
            $curJob = $Matches[1]
            $jobDefaultShell = ''
            $inDefaults = $false
            $inDefaultsRun = $false
            $stepName = ''
            $stepShell = ''
            $i++
            continue
        }
        if ($line -cmatch '^    defaults:\s*$') {
            $inDefaults = $true
            $inDefaultsRun = $false
            $i++
            continue
        }
        if ($inDefaults -and $line -cmatch '^      run:\s*$') {
            $inDefaultsRun = $true
            $i++
            continue
        }
        if ($inDefaultsRun -and $line -cmatch '^        shell:\s*(\S+)\s*$') {
            $jobDefaultShell = $Matches[1]
            $i++
            continue
        }
        if ($line -cmatch '^    [A-Za-z0-9_-]+:' -and $line -cnotmatch '^    defaults:') {
            $inDefaults = $false
            $inDefaultsRun = $false
        }
        if ($line -cmatch '^      - ') {
            $stepName = ''
            $stepShell = ''
            if ($line -cmatch '^      - name:\s*(.+?)\s*$') {
                $stepName = $Matches[1]
            }
        } elseif ($line -cmatch '^        name:\s*(.+?)\s*$') {
            $stepName = $Matches[1]
        } elseif ($line -cmatch '^        shell:\s*(\S+)\s*$') {
            $stepShell = $Matches[1]
        }

        if ($line -cmatch '^        run:\s*(.*)$') {
            $rhs = $Matches[1].Trim()
            $effectiveShell = if ($stepShell) { $stepShell } else { $jobDefaultShell }
            $code = ''
            if ($rhs -cmatch '^[|>][+-]?$') {
                $i++
                $bodyLines = [Collections.Generic.List[string]]::new()
                $baseIndent = -1
                while ($i -lt $lines.Count) {
                    $bl = $lines[$i]
                    if ($bl -cmatch '^\s*$') {
                        $bodyLines.Add('')
                        $i++
                        continue
                    }
                    if ($bl -cmatch '^( +)') {
                        $ind = $Matches[1].Length
                        if ($ind -le 8) { break }
                        if ($baseIndent -lt 0) { $baseIndent = $ind }
                        if ($ind -lt $baseIndent) { break }
                        $bodyLines.Add($bl.Substring($baseIndent))
                        $i++
                    } else {
                        break
                    }
                }
                $code = ($bodyLines -join "`n")
                if ($effectiveShell -ceq 'pwsh') {
                    $blocks.Add([pscustomobject]@{ Job = $curJob; Step = $stepName; Code = $code })
                }
                continue
            } else {
                $code = $rhs.Trim("'", '"')
                if ($effectiveShell -ceq 'pwsh') {
                    $blocks.Add([pscustomobject]@{ Job = $curJob; Step = $stepName; Code = $code })
                }
            }
        }
        $i++
    }
    return $blocks.ToArray()
}

$pwshBlocks = @(Get-ReleasePwshRunBlocks -YmlPath $ReleaseYml)
Assert-True ($pwshBlocks.Count -ge 12) "extracted at least 12 pwsh run blocks from release.yml (got $($pwshBlocks.Count))"
foreach ($blk in $pwshBlocks) {
    $tokens = $null
    $parseErrors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseInput($blk.Code, [ref]$tokens, [ref]$parseErrors)
    $errList = @($parseErrors | Where-Object { $null -ne $_ })
    Assert-True ($errList.Count -eq 0) "AST parse release.yml [$($blk.Job) / $($blk.Step)] has 0 errors (got $($errList.Count): $($errList -join '; '))"
}

if ($AstOnly) {
    Write-Host "test-sign-windows (AST-only): $($script:passed) passed, $($script:failed) failed"
    if ($script:failed -ne 0) {
        exit 1
    }
    exit 0
}

# ---- 2. Dot-source sign-windows.ps1 and test validation & masking ----
Write-Host '=== 2. Validation, masking, and env hygiene ==='
. $SignScript

$ValidEmail = 'signer+ci@example.invalid'
$ValidSeedRaw = 'jbsw y3dp-ehpk 3pxp'
$ValidSeedNorm = 'JBSWY3DPEHPK3PXP'
$ValidThumb = '0123456789abcdef0123456789abcdef01234567'
$SampleCard = '1234567890123456'
$ValidStoreType = 'CLOUDKMS'
$ValidTsa = 'https://tsa-a.example.invalid/ts,https://tsa-b.example.invalid/ts'

function Set-ValidTestEnv {
    param([bool]$WithCard = $true)
    $env:WIN_SIGN_EMAIL = $ValidEmail
    $env:WIN_SIGN_TOTP_SECRET = $ValidSeedRaw
    $env:WIN_SIGN_CERT_SHA1 = $ValidThumb
    $env:WIN_SIGN_STORETYPE = $ValidStoreType
    $env:WIN_SIGN_TSA_URLS = $ValidTsa
    if ($WithCard) {
        $env:WIN_SIGN_CARD = $SampleCard
    } else {
        Remove-Item Env:WIN_SIGN_CARD -ErrorAction SilentlyContinue
    }
    $env:JAVA_TOOL_OPTIONS = '-Xmx1m'
    $env:_JAVA_OPTIONS = '-Xmx1m'
    $env:JDK_JAVA_OPTIONS = '-Xmx1m'
    $env:CLASSPATH = 'C:\evil'
}

try {
    # Positive: with card
    Set-ValidTestEnv -WithCard $true
    $sw = [IO.StringWriter]::new()
    $cfg = Read-SigningConfig -MaskWriter $sw
    $masks = $sw.ToString()
    Assert-True ($cfg.Email -ceq $ValidEmail) 'Read-SigningConfig accepts valid email'
    Assert-True ($cfg.SeedNorm -ceq $ValidSeedNorm) 'Read-SigningConfig normalizes spaced Base32 seed'
    Assert-True ($cfg.StorePass -ceq "$ValidEmail|$ValidSeedNorm") 'Read-SigningConfig builds email|seed storepass'
    Assert-True ($cfg.CertSha1 -ceq $ValidThumb.ToUpperInvariant()) 'Read-SigningConfig uppercases thumbprint'
    Assert-True ($cfg.Card -ceq $SampleCard) 'Read-SigningConfig accepts 16-digit card'
    Assert-True ($cfg.StoreType -ceq $ValidStoreType) 'Read-SigningConfig accepts valid storetype'
    Assert-True ($cfg.TsaUrls -ceq $ValidTsa) 'Read-SigningConfig accepts valid TSA list'
    Assert-True ($masks.Contains("::add-mask::$ValidSeedRaw")) 'masks raw seed'
    Assert-True ($masks.Contains("::add-mask::$ValidSeedNorm")) 'masks normalized seed'
    Assert-True ($masks.Contains("::add-mask::$ValidEmail")) 'masks email'
    Assert-True ($masks.Contains("::add-mask::$([Uri]::EscapeDataString($ValidEmail).Replace('%', '%25'))")) 'masks URL-escaped email with %25 workflow command encoding'
    Assert-True ($masks.Contains("::add-mask::$ValidEmail|$ValidSeedNorm")) 'masks storepass'
    Assert-True ($masks.Contains("::add-mask::$SampleCard")) 'masks card'
    $swPct = [IO.StringWriter]::new()
    Write-WorkflowMask -Value 'tok%25val%end' -Writer $swPct
    Assert-True ($swPct.ToString().Contains('::add-mask::tok%2525val%25end')) 'Write-WorkflowMask escapes % as %25 for GitHub Actions workflow commands'
    foreach ($cleared in @('WIN_SIGN_EMAIL', 'WIN_SIGN_TOTP_SECRET', 'WIN_SIGN_CARD', 'WIN_SIGN_STOREPASS', 'JAVA_TOOL_OPTIONS', '_JAVA_OPTIONS', 'JDK_JAVA_OPTIONS', 'CLASSPATH')) {
        Assert-True (-not (Test-Path -LiteralPath "Env:$cleared")) "Read-SigningConfig cleared Env:$cleared"
    }

    # Positive: without card
    Set-ValidTestEnv -WithCard $false
    $sw2 = [IO.StringWriter]::new()
    $cfgNoCard = Read-SigningConfig -MaskWriter $sw2
    Assert-True ($null -eq $cfgNoCard.Card) 'Read-SigningConfig allows omitted WIN_SIGN_CARD'

    # Real [Console]::Out emission check in child pwsh process
    $pwshExe = (Get-Process -Id $PID).Path
    $childOut = & $pwshExe -NoProfile -Command ". '$SignScript'; Write-WorkflowMask -Value 'MASK_CHECK_TOKEN_42'"
    $childText = ($childOut | Out-String)
    Assert-True ($childText.Contains('::add-mask::MASK_CHECK_TOKEN_42')) 'Write-WorkflowMask emits directly to Console.Out'

    # Hostile CR/LF rejected via Env: BEFORE emitting ANY ::add-mask:: (Win32 SetEnvironmentVariableW
    # truncates at embedded NUL, so NUL is verified directly in memory immediately below).
    foreach ($badChar in @("`r", "`n")) {
        foreach ($badField in @('WIN_SIGN_EMAIL', 'WIN_SIGN_TOTP_SECRET', 'WIN_SIGN_CARD')) {
            Set-ValidTestEnv -WithCard $true
            Set-Item -LiteralPath "Env:$badField" -Value ("abc" + $badChar + "def")
            $swBad = [IO.StringWriter]::new()
            Assert-Throws { $null = Read-SigningConfig -MaskWriter $swBad } 'disallowed control characters' "rejects control char in $badField"
            Assert-True ([string]::IsNullOrEmpty($swBad.ToString())) "emits zero ::add-mask:: lines when $badField has control char"
        }
    }
    foreach ($badField in @('WIN_SIGN_EMAIL', 'WIN_SIGN_TOTP_SECRET', 'WIN_SIGN_CARD')) {
        Assert-Throws { Assert-RawEnvSafe -Name $badField -Value ("abc`0def") } 'disallowed control characters' "Assert-RawEnvSafe rejects embedded NUL in $badField"
    }
    $swNul = [IO.StringWriter]::new()
    Assert-Throws { Write-WorkflowMask -Value ("tok`0en") -Writer $swNul } 'containing CR/LF/NUL' 'Write-WorkflowMask rejects embedded NUL'
    Assert-True ([string]::IsNullOrEmpty($swNul.ToString())) 'Write-WorkflowMask emits zero lines on embedded NUL'
    Assert-Throws { $null = Format-JavaArgFileToken -Token ("bad`0token") } 'disallowed CR/LF/NUL' 'Format-JavaArgFileToken rejects embedded NUL'

    # Hostile email, seed, thumbprint, card, storetype
    foreach ($badEmail in @('', 'no-at-sign', 'a|b@example.invalid', 'a b@example.invalid', "a`tb@example.invalid")) {
        Set-ValidTestEnv -WithCard $false
        $env:WIN_SIGN_EMAIL = $badEmail
        Assert-Throws { $null = Read-SigningConfig -MaskWriter ([IO.StringWriter]::new()) } 'WIN_SIGN_EMAIL' "rejects hostile email '$badEmail'"
    }
    foreach ($badSeed in @('', 'SHORT', '0189018901890189', 'JBSWY3DPEHPK3PXP=======', 'JBSWY3DPEHPK3PX!')) {
        Set-ValidTestEnv -WithCard $false
        $env:WIN_SIGN_TOTP_SECRET = $badSeed
        Assert-Throws { $null = Read-SigningConfig -MaskWriter ([IO.StringWriter]::new()) } 'WIN_SIGN_TOTP_SECRET' "rejects hostile seed '$badSeed'"
    }
    foreach ($badThumb in @('', '0123456789abcdef0123456789abcdef0123456', '0123456789abcdef0123456789abcdef012345678', 'zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz')) {
        Assert-Throws { $null = Test-ValidatedThumbprint -Thumbprint $badThumb } 'WIN_SIGN_CERT_SHA1' "rejects hostile thumbprint '$badThumb'"
    }
    $arabicDigitsCard = ([string][char]0x0660) * 16
    foreach ($rejectCard in @('123456789012345', '12345678901234567', '123456789012345a', '--keystore', $arabicDigitsCard)) {
        Set-ValidTestEnv -WithCard $true
        $env:WIN_SIGN_CARD = $rejectCard
        Assert-Throws { $null = Read-SigningConfig -MaskWriter ([IO.StringWriter]::new()) } 'WIN_SIGN_CARD' "rejects hostile card '$rejectCard'"
    }
    foreach ($badStore in @('', 'AB', 'cloudkms', '-CLOUDKMS', '1CLOUDKMS', 'CLOUD-KMS', 'CLOUD KMS', ('A' * 33))) {
        Assert-Throws { $null = Test-ValidatedStoreType -StoreType $badStore } 'WIN_SIGN_STORETYPE' "rejects hostile storetype '$badStore'"
    }

    # Hostile TSA URLs (SEC-09 SSRF & flag injection)
    $hostileTsas = @(
        '',
        'https://tsa-a.example.invalid/ts, https://tsa-b.example.invalid/ts',
        'https://tsa-a.example.invalid/ts,',
        ',https://tsa-a.example.invalid/ts',
        'https://tsa-a.example.invalid/ts,,https://tsa-b.example.invalid/ts',
        'https://a.example.invalid,https://b.example.invalid,https://c.example.invalid,https://d.example.invalid,https://e.example.invalid',
        'ftp://tsa.example.invalid/ts',
        'HTTPS://tsa.example.invalid/ts',
        '--storepass',
        'http://127.0.0.1/ts',
        'http://169.254.169.254/latest/meta-data',
        'http://[::1]/ts',
        'http://localhost/ts',
        'https://sub.localhost/ts',
        'https://tsa.local/ts',
        'https://tsa.internal/ts',
        'https://user@tsa.example.invalid/ts',
        'https://tsa.example.invalid/ts?a=1',
        'https://tsa.example.invalid/ts#frag',
        'https://tsa.example.invalid:8443/ts',
        'http://tsa.example.invalid:443/ts',
        'https://tsa.123/ts',
        'https://tsa.example.invalid/../secret'
    )
    foreach ($badTsa in $hostileTsas) {
        Assert-Throws { $null = Test-ValidatedTsaUrls -RawUrls $badTsa } 'WIN_SIGN_TSA_URLS' "rejects hostile TSA URL '$badTsa'"
    }
    Assert-True ((Test-ValidatedTsaUrls -RawUrls 'http://tsa.example.invalid/ts') -ceq 'http://tsa.example.invalid/ts') 'accepts single http domain TSA URL'
    Assert-True ((Test-ValidatedTsaUrls -RawUrls 'https://tsa.example.invalid:443/ts') -ceq 'https://tsa.example.invalid:443/ts') 'accepts default port 443 on https TSA URL'

    # ---- 3. JDK 21 JEP 293 @argfile escaping, secret isolation, and finally cleanup ----
    Write-Host '=== 3. JDK 21 @argfile generation, escaping, and finally cleanup ==='
    $tokEscaped = Format-JavaArgFileToken -Token 'C:\Work\ci admin\temp\my "dir"\file.dll'
    Assert-True ($tokEscaped -ceq '"C:\\Work\\ci admin\\temp\\my \"dir\"\\file.dll"') "JEP 293 escapes backslashes and quotes (got $tokEscaped)"
    Assert-Throws { $null = Format-JavaArgFileToken -Token "bad`ntoken" } 'disallowed CR/LF/NUL' 'Format-JavaArgFileToken rejects newline'

    $testRoot = Join-Path ([IO.Path]::GetTempPath()) ('shanjie-sign-test-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $testRoot -Force | Out-Null
    try {
        $cacheDir = Initialize-SigningCacheDir -CacheDir (Join-Path $testRoot 'jsign-cache')
        $fakeJar = Join-Path $testRoot 'jsign.jar'
        $fakePe = Join-Path $testRoot 'sample.dll'
        [IO.File]::WriteAllText($fakeJar, 'jar', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($fakePe, 'pe', [Text.UTF8Encoding]::new($false))

        # Test argfile with card
        $af1 = New-JsignArgFile -CacheDir $cacheDir -JsignJar $fakeJar -Config $cfg -TargetFiles @($fakePe)
        $af1Text = [IO.File]::ReadAllText($af1)
        Assert-True ($af1Text.Contains('"--storepass"') -and $af1Text.Contains('"env:WIN_SIGN_STOREPASS"')) 'argfile uses env:WIN_SIGN_STOREPASS'
        Assert-True (-not $af1Text.Contains($cfg.StorePass) -and -not $af1Text.Contains($cfg.Email) -and -not $af1Text.Contains($cfg.SeedNorm)) 'argfile never contains storepass/email/seed'
        Assert-True ($af1Text.Contains('"--keystore"') -and $af1Text.Contains("`"$SampleCard`"")) 'argfile carries optional --keystore card'
        Assert-True (-not ($af1Text -match '"(--debug|-d|-Djavax\.net\.debug)"')) 'argfile never passes debug flags'
        $escapedBackslashJar = $fakeJar.Replace('\', '\\')
        Assert-True ($af1Text.Contains("`"$escapedBackslashJar`"")) 'argfile escapes Windows backslashes in jar path'
        Remove-Item -LiteralPath $af1 -Force

        # Test argfile without card
        $af2 = New-JsignArgFile -CacheDir $cacheDir -JsignJar $fakeJar -Config $cfgNoCard -TargetFiles @($fakePe)
        $af2Text = [IO.File]::ReadAllText($af2)
        Assert-True (-not $af2Text.Contains('"--keystore"')) 'argfile omits --keystore when WIN_SIGN_CARD is unset'
        Remove-Item -LiteralPath $af2 -Force

        # Test Invoke-JsignFile tightly scopes WIN_SIGN_STOREPASS, deletes argfile in finally, and scrubs secrets on error
        $capturedArgFilePath = ''
        $seenStorePassDuringCall = ''
        Assert-Throws {
            $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDir -Config $cfg -JavaRunner {
                param($af)
                $script:capturedArgFilePath = $af
                $script:seenStorePassDuringCall = $env:WIN_SIGN_STOREPASS
                return [pscustomobject]@{
                    ExitCode = 1
                    Output   = @("auth failed for $($cfg.StorePass) card=$SampleCard email=$([Uri]::EscapeDataString($ValidEmail))")
                }
            }
        } 'jsign failed.*\[REDACTED\]' 'Invoke-JsignFile throws scrubbed output on non-zero exit'
        Assert-True ($script:seenStorePassDuringCall -ceq $cfg.StorePass) 'WIN_SIGN_STOREPASS was set during java call'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_STOREPASS)) 'WIN_SIGN_STOREPASS was cleared in finally after failure'
        Assert-True (-not [string]::IsNullOrEmpty($script:capturedArgFilePath) -and -not (Test-Path -LiteralPath $script:capturedArgFilePath)) 'argfile was deleted in finally after failure'

        # Argfile delete failure on exit 0 must fail Invoke-JsignFile (not return signed path)
        if ($IsWindows) {
            $script:lockedHandle = $null
            $script:lockedArgFile = ''
            try {
                Assert-Throws {
                    $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDir -Config $cfg -JavaRunner {
                        param($af)
                        $script:lockedArgFile = $af
                        $script:lockedHandle = [IO.File]::Open($af, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
                        return [pscustomobject]@{
                            ExitCode = 0
                            Output   = @('Signed OK')
                        }
                    }
                } 'failed to delete signing argfile' 'Invoke-JsignFile fails if argfile cannot be deleted after signing'
            } finally {
                if ($null -ne $script:lockedHandle) {
                    $script:lockedHandle.Dispose()
                    $script:lockedHandle = $null
                }
                if (-not [string]::IsNullOrEmpty($script:lockedArgFile) -and (Test-Path -LiteralPath $script:lockedArgFile)) {
                    Remove-Item -LiteralPath $script:lockedArgFile -Force -ErrorAction SilentlyContinue
                }
            }
        }

        # Direct scrub check: no secret leaks in scrubbed output
        $rawErr = "err $($cfg.StorePass) $($cfg.SeedNorm) $($cfg.Email) $([Uri]::EscapeDataString($cfg.Email)) $SampleCard"
        $scrubbedErr = Remove-SecretFromText -Text $rawErr -Secrets $cfg.Secrets
        foreach ($s in $cfg.Secrets) {
            Assert-True (-not $scrubbedErr.Contains($s)) "Remove-SecretFromText removes secret length $($s.Length)"
        }

        # Live java @argfile test when java is available on PATH
        $javaCmd = Get-Command java -ErrorAction SilentlyContinue
        if ($null -ne $javaCmd) {
            $probeArgFile = Join-Path $cacheDir 'java-probe.args'
            $probeLine1 = Format-JavaArgFileToken -Token ('-Dshanjie.probe.path=' + $cacheDir)
            $probeLine2 = Format-JavaArgFileToken -Token '-version'
            [IO.File]::WriteAllText($probeArgFile, "$probeLine1`n$probeLine2`n", [Text.UTF8Encoding]::new($false))
            try {
                $global:LASTEXITCODE = 0
                $null = & java "@$probeArgFile" 2>&1
                Assert-True ($LASTEXITCODE -eq 0) "live java @argfile parsed escaped Windows path cleanly (exit $LASTEXITCODE)"
            } finally {
                Remove-Item -LiteralPath $probeArgFile -Force -ErrorAction SilentlyContinue
            }
        } else {
            Write-Host 'NOTE: java not on PATH; skipped live java @argfile parse probe'
        }

        # ---- 4. Owner-ACL and junction-safe cache wipe (SEC-04) ----
        Write-Host '=== 4. Owner-ACL and junction-safe cache wipe ==='
        if ($IsWindows) {
            $acl = Get-Acl -LiteralPath $cacheDir
            Assert-True ($acl.AreAccessRulesProtected) 'cacheDir disables ACL inheritance'
            $userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
            $ruleSids = @($acl.Access | ForEach-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value })
            Assert-True ($ruleSids -contains $userSid) 'cacheDir ACL grants current user SID'
            Assert-True ($ruleSids -contains 'S-1-5-18') 'cacheDir ACL grants SYSTEM (S-1-5-18)'
            Assert-True (-not ($ruleSids -contains 'S-1-1-0') -and -not ($ruleSids -contains 'S-1-5-32-545') -and -not ($ruleSids -contains 'S-1-5-11')) 'cacheDir ACL excludes Everyone, BUILTIN Users, and Authenticated Users'
        }

        # Normal wipe removes populated cache directory
        [IO.File]::WriteAllText((Join-Path $cacheDir 'token.cache'), 'dummy', [Text.UTF8Encoding]::new($false))
        Clear-SigningCacheDirs -CandidateDirs @($cacheDir)
        Assert-True (-not (Test-Path -LiteralPath $cacheDir)) 'Clear-SigningCacheDirs removes populated normal cache directory'

        # Junction safety test (under RUNNER_TEMP if available, else temp dir)
        $junctionBase = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP) -and (Test-Path -LiteralPath $env:RUNNER_TEMP -PathType Container)) {
            Join-Path $env:RUNNER_TEMP ('shanjie-junc-test-' + [Guid]::NewGuid().ToString('N'))
        } else {
            Join-Path $testRoot 'junc-test'
        }
        $victimDir = Join-Path $junctionBase 'victim'
        $canaryFile = Join-Path $victimDir 'canary.txt'
        $junctionPath = Join-Path $junctionBase 'jsign-cache-junction'
        $normalSibling = Join-Path $junctionBase 'jsign-cache-normal'
        New-Item -ItemType Directory -Path $victimDir -Force | Out-Null
        New-Item -ItemType Directory -Path $normalSibling -Force | Out-Null
        [IO.File]::WriteAllText($canaryFile, 'do-not-delete', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText((Join-Path $normalSibling 'tok'), 'erase-me', [Text.UTF8Encoding]::new($false))
        try {
            if ($IsWindows) {
                $null = New-Item -ItemType Junction -Path $junctionPath -Target $victimDir
            } else {
                $null = New-Item -ItemType SymbolicLink -Path $junctionPath -Target $victimDir
            }
            Assert-Throws { $null = Initialize-SigningCacheDir -CacheDir $junctionPath } 'reparse point' 'Initialize-SigningCacheDir refuses reparse point/junction'
            Assert-Throws { Clear-SigningCacheDirs -CandidateDirs @($junctionPath, $normalSibling) } 'reparse point' 'Clear-SigningCacheDirs refuses to follow junction'
            Assert-True (Test-Path -LiteralPath $canaryFile -PathType Leaf) 'junction target canary.txt remains untouched'
            Assert-True (-not (Test-Path -LiteralPath $normalSibling)) 'normal sibling cache dir was still wiped despite junction error'
        } finally {
            if (Test-Path -LiteralPath $junctionPath) {
                [IO.Directory]::Delete($junctionPath, $false)
            }
            if (Test-Path -LiteralPath $junctionBase) {
                Remove-Item -LiteralPath $junctionBase -Recurse -Force -ErrorAction SilentlyContinue
            }
        }

        # ---- 5. Find-SignTool [version] descending sort (SEC-06) ----
        Write-Host '=== 5. Find-SignTool [version] sort & Verify-SignedFile checks ==='
        $fakeKits = Join-Path $testRoot 'kits-bin'
        foreach ($v in @('10.0.9999.0', '10.0.22621.0', '10.0.26100.0', '10.0.100000.0', 'not-a-version')) {
            $x64Dir = Join-Path $fakeKits "$v\x64"
            New-Item -ItemType Directory -Path $x64Dir -Force | Out-Null
            [IO.File]::WriteAllText((Join-Path $x64Dir 'signtool.exe'), 'stub', [Text.UTF8Encoding]::new($false))
        }
        $foundSt = Find-SignTool -KitsBinRoot $fakeKits
        Assert-True ($foundSt -like '*10.0.100000.0*signtool.exe') "Find-SignTool sorts by [version] descending (picked $foundSt)"

        # ---- 6. Test-SignToolVerifyOutput & Test-AuthenticodeSignatureResult (SEC-06) ----
        $rootHash = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA'
        $interHash = 'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'
        $leafHash = $ValidThumb.ToUpperInvariant()
        $goodOut = @"
Verifying: C:\build\sample.dll

Signature Index: 0 (Primary Signature)
Hash of file (sha256): 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef

Signing Certificate Chain:
    Issued to: Root CA
    Issued by: Root CA
    Expires:   Fri Jan 01 00:00:00 2038
    SHA1 hash: $rootHash

        Issued to: Intermediate CA
        Issued by: Root CA
        Expires:   Fri Jan 01 00:00:00 2035
        SHA1 hash: $interHash

            Issued to: Example Signer
            Issued by: Intermediate CA
            Expires:   Fri Jan 01 00:00:00 2030
            SHA1 hash: $leafHash

The signature is timestamped: Tue Dec 15 12:00:00 2026
Timestamp Verified by:
    Issued to: TSA Root
    Issued by: TSA Root
    Expires:   Fri Jan 01 00:00:00 2038
    SHA1 hash: CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC
"@
        Test-SignToolVerifyOutput -ExitCode 0 -Output $goodOut -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll'
        $script:passed++

        # Hostile: exit code 2 (warning/untrusted) must be rejected
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 2 -Output $goodOut -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'exit 2' 'rejects signtool exit code 2'
        # Hostile: exit code 1
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 1 -Output $goodOut -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'exit 1' 'rejects signtool exit code 1'
        # Hostile: SHA-1 only
        $sha1Only = $goodOut -replace 'Hash of file \(sha256\):', 'Hash of file (sha1):'
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $sha1Only -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'SHA-256' 'rejects SHA-1-only signature'
        # Hostile: dual signature (Signature Index: 1)
        $dualSig = $goodOut + "`nSignature Index: 1 (Secondary Signature)`n"
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $dualSig -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'secondary signature' 'rejects dual Signature Index: 1'
        # Hostile: missing Signature Index: 0
        $noIdx0 = $goodOut -replace 'Signature Index: 0 \(Primary Signature\)', ''
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $noIdx0 -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'Signature Index: 0' 'rejects missing Signature Index: 0'
        # Hostile: wrong leaf thumbprint (even when intermediate matches expected!)
        $wrongLeafExplicit = $goodOut.Replace("SHA1 hash: $interHash", "SHA1 hash: $leafHash").Replace("SHA1 hash: $leafHash`r`n`r`nThe signature", "SHA1 hash: DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD`r`n`r`nThe signature").Replace("SHA1 hash: $leafHash`n`nThe signature", "SHA1 hash: DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD`n`nThe signature")
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $wrongLeafExplicit -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'leaf signer SHA1 hash mismatch' 'rejects wrong leaf thumbprint even if intermediate matches'
        # Hostile: missing timestamp line
        $noTs = $goodOut -replace 'The signature is timestamped:.*', ''
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $noTs -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'timestamp' 'rejects missing timestamp confirmation'
        # Hostile: missing Timestamp Verified by:
        $noTsVer = $goodOut -replace 'Timestamp Verified by:', ''
        Assert-Throws { Test-SignToolVerifyOutput -ExitCode 0 -Output $noTsVer -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll' } 'Timestamp Verified by' 'rejects missing Timestamp Verified by section'

        # Authenticode signature object checks
        $goodSigObj = [pscustomobject]@{
            Status                 = 'Valid'
            SignerCertificate      = [pscustomobject]@{ Thumbprint = $ValidThumb }
            TimeStamperCertificate = [pscustomobject]@{ Thumbprint = 'CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC' }
        }
        Test-AuthenticodeSignatureResult -Signature $goodSigObj -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll'
        $script:passed++

        Assert-Throws {
            Test-AuthenticodeSignatureResult -Signature ([pscustomobject]@{ Status = 'NotSigned'; SignerCertificate = $goodSigObj.SignerCertificate; TimeStamperCertificate = $goodSigObj.TimeStamperCertificate }) -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll'
        } 'expected ''Valid''' 'rejects Authenticode Status != Valid'
        Assert-Throws {
            Test-AuthenticodeSignatureResult -Signature ([pscustomobject]@{ Status = 'Valid'; SignerCertificate = [pscustomobject]@{ Thumbprint = 'EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE' }; TimeStamperCertificate = $goodSigObj.TimeStamperCertificate }) -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll'
        } 'thumbprint mismatch' 'rejects Authenticode wrong thumbprint'
        Assert-Throws {
            Test-AuthenticodeSignatureResult -Signature ([pscustomobject]@{ Status = 'Valid'; SignerCertificate = $goodSigObj.SignerCertificate; TimeStamperCertificate = $null }) -ExpectedThumbprint $ValidThumb -FileLabel 'sample.dll'
        } 'TimeStamperCertificate' 'rejects Authenticode null TimeStamperCertificate'

        # ---- 7. WIN-SIGN-NAME-1: ProgramName validation, Base64, and fail-open guards (SEC-NAME-02, SEC-NAME-10) ----
        Write-Host '=== 7. ProgramName validation, Base64, and fail-open guards ==='
        $ProductNameZh = [string]::new([char[]]@(0x5584, 0x89E3, 0x8F38, 0x5165, 0x6CD5))
        $ProductNameB64 = '5ZaE6Kej6Ly45YWl5rOV'
        $ProductNameHex = '5584 89e3 8f38 5165 6cd5'
        $LauncherPath = Join-Path $PSScriptRoot 'JsignNameLauncher.java'

        Assert-True ((Test-ValidatedProgramName -ProgramName $ProductNameZh) -ceq $ProductNameZh) 'Test-ValidatedProgramName accepts zh-TW product name'
        Assert-True ((ConvertTo-ProgramNameBase64 -ProgramName $ProductNameZh) -ceq $ProductNameB64) 'ConvertTo-ProgramNameBase64 matches exact UTF-8 Base64'
        Assert-True ((Test-ValidatedProgramName -ProgramName 'Shanjie IME') -ceq 'Shanjie IME') 'Test-ValidatedProgramName accepts pure ASCII product name'

        $invalidNames = @(
            @{ Label = 'null'; Value = $null },
            @{ Label = 'empty'; Value = '' },
            @{ Label = 'ascii-spaces'; Value = '   ' },
            @{ Label = 'ideographic-space-U+3000'; Value = ([string][char]0x3000) },
            @{ Label = 'CR'; Value = "a`rb" },
            @{ Label = 'LF'; Value = "a`nb" },
            @{ Label = 'NUL'; Value = "a`0b" },
            @{ Label = 'TAB'; Value = "a`tb" },
            @{ Label = 'C1-U+0085'; Value = ("a" + [char]0x0085 + "b") },
            @{ Label = 'U+2028'; Value = ("a" + [char]0x2028 + "b") },
            @{ Label = 'U+2029'; Value = ("a" + [char]0x2029 + "b") },
            @{ Label = 'Bidi-RLO-U+202E'; Value = ("a" + [char]0x202E + "b") },
            @{ Label = 'BOM-U+FEFF'; Value = ([string][char]0xFEFF + 'abc') },
            @{ Label = 'surrogate-U+1F600'; Value = ('a' + [char]::ConvertFromUtf32(0x1F600) + 'b') },
            @{ Label = 'len-129'; Value = ('A' * 129) },
            @{ Label = 'leading-hyphen'; Value = '-flag' }
        )
        foreach ($case in $invalidNames) {
            Assert-Throws { $null = Test-ValidatedProgramName -ProgramName $case.Value } 'ProgramName' "Test-ValidatedProgramName rejects $($case.Label)"
        }

        # Explicit empty/null ProgramName binding must fail-closed (never silently downgrade to -jar or skip opus check).
        Assert-Throws { Invoke-SignWindowsMain -Mode SignFiles -ProgramName '' } 'ProgramName' 'Invoke-SignWindowsMain -Mode SignFiles -ProgramName empty fails closed'
        Assert-Throws { Invoke-SignWindowsMain -Mode VerifyFiles -ProgramName '' } 'ProgramName' 'Invoke-SignWindowsMain -Mode VerifyFiles -ProgramName empty fails closed'
        Assert-Throws { Invoke-SignWindowsMain -Mode SignFiles -ProgramName $null } 'ProgramName' 'Invoke-SignWindowsMain -Mode SignFiles -ProgramName null fails closed'
        Assert-Throws {
            $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDir -Config $cfg -ProgramName '' -JavaRunner {
                param($af)
                return [pscustomobject]@{ ExitCode = 0; Output = @() }
            }
        } 'ProgramName' 'Invoke-JsignFile -ProgramName empty fails closed'
        Assert-Throws {
            Verify-SignedFile -Path $fakePe -ExpectedThumbprint $ValidThumb -ExpectedProgramName ''
        } 'ProgramName' 'Verify-SignedFile -ExpectedProgramName empty fails closed'

        # ---- 8. WIN-SIGN-NAME-1: New-JsignArgFile -cp mode, Resolve-JsignNameLauncherPath, Invoke-JsignFile (SEC-NAME-03) ----
        Write-Host '=== 8. JsignNameLauncher argfile, classpath validation, and env lifecycle ==='
        $cacheDirName = Initialize-SigningCacheDir -CacheDir (Join-Path $testRoot 'jsign-cache-name')

        # Clear-SigningEnvironment must clear WIN_SIGN_PROGRAM_NAME_B64 and _JAVA_LAUNCHER_DEBUG.
        $env:WIN_SIGN_PROGRAM_NAME_B64 = 'dummy'
        $env:_JAVA_LAUNCHER_DEBUG = '1'
        Clear-SigningEnvironment
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64)) 'Clear-SigningEnvironment clears WIN_SIGN_PROGRAM_NAME_B64'
        Assert-True (-not (Test-Path -LiteralPath Env:_JAVA_LAUNCHER_DEBUG)) 'Clear-SigningEnvironment clears _JAVA_LAUNCHER_DEBUG'

        # Omitted -ProgramName uses -jar and leaves WIN_SIGN_PROGRAM_NAME_B64 unset.
        $script:omittedArgText = ''
        $script:omittedHasNameEnv = $true
        $env:WIN_SIGN_PROGRAM_NAME_B64 = 'stale-value'
        $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDirName -Config $cfg -JavaRunner {
            param($af)
            $script:omittedArgText = [IO.File]::ReadAllText($af)
            $script:omittedHasNameEnv = Test-Path -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64
            return [pscustomobject]@{ ExitCode = 0; Output = @('Signed OK') }
        }
        Assert-True ($script:omittedArgText.Contains('"-jar"') -and -not $script:omittedArgText.Contains('JsignNameLauncher.java')) 'omitted -ProgramName keeps -jar path'
        Assert-True (-not $script:omittedHasNameEnv) 'omitted -ProgramName ensures WIN_SIGN_PROGRAM_NAME_B64 is unset during java call'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_STOREPASS)) 'omitted -ProgramName clears WIN_SIGN_STOREPASS after exit 0'

        # Bound -ProgramName uses -cp <jar> --source 21 <launcher>, pure ASCII argfile, sets/clears env on both success & failure.
        $script:namedArgBytes = [byte[]]@()
        $script:namedArgText = ''
        $script:seenNameB64Ok = ''
        $script:seenStorePassOk = ''
        $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDirName -Config $cfg -ProgramName $ProductNameZh -JavaRunner {
            param($af)
            $script:namedArgBytes = [IO.File]::ReadAllBytes($af)
            $script:namedArgText = [Text.Encoding]::ASCII.GetString($script:namedArgBytes)
            $script:seenNameB64Ok = $env:WIN_SIGN_PROGRAM_NAME_B64
            $script:seenStorePassOk = $env:WIN_SIGN_STOREPASS
            return [pscustomobject]@{ ExitCode = 0; Output = @('Signed OK') }
        }
        $allAsciiArg = ($script:namedArgBytes.Length -gt 0) -and ((@($script:namedArgBytes | Where-Object { $_ -ge 128 })).Count -eq 0)
        Assert-True $allAsciiArg 'named-mode @argfile is 100% 7-bit ASCII'
        Assert-True ($script:namedArgText.Contains('"-cp"') -and $script:namedArgText.Contains('"--source"') -and $script:namedArgText.Contains('"21"') -and $script:namedArgText.Contains('JsignNameLauncher.java')) 'named-mode @argfile uses -cp <jar> --source 21 <JsignNameLauncher.java>'
        Assert-True (-not $script:namedArgText.Contains('"-jar"') -and -not $script:namedArgText.Contains('"--name"') -and -not $script:namedArgText.Contains($ProductNameZh)) 'named-mode @argfile omits -jar, --name, and plaintext ProgramName'
        Assert-True (-not $script:namedArgText.Contains($cfg.StorePass) -and -not $script:namedArgText.Contains($cfg.Email) -and -not $script:namedArgText.Contains($cfg.SeedNorm)) 'named-mode @argfile contains no secrets'
        Assert-True ($script:seenNameB64Ok -ceq $ProductNameB64) 'WIN_SIGN_PROGRAM_NAME_B64 set to exact Base64 during java call'
        Assert-True ($script:seenStorePassOk -ceq $cfg.StorePass) 'WIN_SIGN_STOREPASS set during named java call'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_STOREPASS)) 'WIN_SIGN_STOREPASS cleared after named exit 0'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64)) 'WIN_SIGN_PROGRAM_NAME_B64 cleared after named exit 0'

        # Failure path also clears both env vars and deletes argfile.
        $script:failedNamedAf = ''
        Assert-Throws {
            $null = Invoke-JsignFile -FilePath $fakePe -JsignJar $fakeJar -CacheDir $cacheDirName -Config $cfg -ProgramName $ProductNameZh -JavaRunner {
                param($af)
                $script:failedNamedAf = $af
                return [pscustomobject]@{ ExitCode = 1; Output = @("fail $($cfg.StorePass)") }
            }
        } 'jsign failed.*\[REDACTED\]' 'named-mode Invoke-JsignFile scrubs secret on failure'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_STOREPASS)) 'WIN_SIGN_STOREPASS cleared after named failure'
        Assert-True (-not (Test-Path -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64)) 'WIN_SIGN_PROGRAM_NAME_B64 cleared after named failure'
        Assert-True (-not (Test-Path -LiteralPath $script:failedNamedAf)) 'named-mode argfile deleted in finally after failure'

        # Negative classpath & launcher path checks (SEC-NAME-03).
        $resolvedLauncher = Resolve-JsignNameLauncherPath
        Assert-True ($resolvedLauncher.EndsWith('JsignNameLauncher.java', [StringComparison]::Ordinal)) 'Resolve-JsignNameLauncherPath resolves default JsignNameLauncher.java'
        foreach ($badJar in @(
            'C:\evil;C:\other\jsign.jar',
            'C:\evil\*\jsign.jar',
            "C:\dir\jsign-$ProductNameZh.jar",
            'C:\dir:extra\jsign.jar',
            'relative:colon\jsign.jar',
            '-leading-hyphen.jar'
        )) {
            Assert-Throws {
                $null = New-JsignArgFile -CacheDir $cacheDirName -JsignJar $badJar -Config $cfg -TargetFiles @($fakePe) -LauncherPath $resolvedLauncher
            } 'JsignJar' "New-JsignArgFile rejects hostile classpath jar '$badJar'"
        }
        $badExtLauncher = Join-Path $testRoot 'BadLauncher.txt'
        $badCaseLauncher = Join-Path $testRoot 'BadLauncher.JAVA'
        $badAsciiLauncher = Join-Path $testRoot ("Launcher-$ProductNameZh.java")
        [IO.File]::WriteAllText($badExtLauncher, 'class X {}', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($badCaseLauncher, 'class X {}', [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($badAsciiLauncher, 'class X {}', [Text.UTF8Encoding]::new($false))
        Assert-Throws { $null = Resolve-JsignNameLauncherPath -LauncherPath $badExtLauncher } '\.java' 'Resolve-JsignNameLauncherPath rejects non-.java extension'
        Assert-Throws { $null = Resolve-JsignNameLauncherPath -LauncherPath $badCaseLauncher } '\.java' 'Resolve-JsignNameLauncherPath rejects uppercase .JAVA extension'
        Assert-Throws { $null = Resolve-JsignNameLauncherPath -LauncherPath $badAsciiLauncher } '7-bit ASCII' 'Resolve-JsignNameLauncherPath rejects non-ASCII launcher path'
        $launcherLinkDir = Join-Path $testRoot 'launcher-link-dir'
        $launcherLinkTarget = Join-Path $testRoot 'launcher-real-dir'
        New-Item -ItemType Directory -Path $launcherLinkTarget -Force | Out-Null
        [IO.File]::WriteAllText((Join-Path $launcherLinkTarget 'LinkLauncher.java'), 'class X {}', [Text.UTF8Encoding]::new($false))
        $launcherLinkPath = Join-Path $testRoot 'LinkLauncher.java'
        $createdLauncherLink = $false
        try {
            if ($IsWindows) {
                $null = New-Item -ItemType Junction -Path $launcherLinkDir -Target $launcherLinkTarget
                # Also verify direct reparse-point check on a symlinked launcher file if allowed, else test junction via directory leaf check.
                try {
                    $null = New-Item -ItemType SymbolicLink -Path $launcherLinkPath -Target (Join-Path $launcherLinkTarget 'LinkLauncher.java')
                    $createdLauncherLink = $true
                } catch {
                    $createdLauncherLink = $false
                }
            } else {
                $null = New-Item -ItemType SymbolicLink -Path $launcherLinkPath -Target (Join-Path $launcherLinkTarget 'LinkLauncher.java')
                $createdLauncherLink = $true
            }
            if ($createdLauncherLink) {
                Assert-Throws { $null = Resolve-JsignNameLauncherPath -LauncherPath $launcherLinkPath } 'reparse point' 'Resolve-JsignNameLauncherPath rejects symlinked launcher'
            }
            if (Test-Path -LiteralPath $launcherLinkDir) {
                Assert-True (Test-IsReparsePoint -Path $launcherLinkDir) 'junction directory is detected as reparse point'
            }
        } finally {
            if (Test-Path -LiteralPath $launcherLinkPath) {
                [IO.File]::Delete($launcherLinkPath)
            }
            if (Test-Path -LiteralPath $launcherLinkDir) {
                [IO.Directory]::Delete($launcherLinkDir, $false)
            }
        }

        # ---- 9. WIN-SIGN-NAME-1: Real JDK 21 JsignNameLauncher.java live probe (SEC-NAME-04, SEC-NAME-09, SEC-NAME-10) ----
        Write-Host '=== 9. Real JDK 21 JsignNameLauncher.java live probe ==='
        $isCiEnv = ($env:CI -ceq 'true') -or ($env:GITHUB_ACTIONS -ceq 'true')
        $javaExe = Get-Command java -ErrorAction SilentlyContinue
        $javacExe = Get-Command javac -ErrorAction SilentlyContinue
        $jarExe = Get-Command jar -ErrorAction SilentlyContinue
        $javaMajor = 0
        if ($null -ne $javaExe) {
            $verText = ((& java -version 2>&1) | ForEach-Object { "$_" }) -join "`n"
            if ($verText -match 'version "(\d+)') {
                $javaMajor = [int]$Matches[1]
            }
        }
        if ($null -eq $javaExe -or $null -eq $javacExe -or $null -eq $jarExe -or $javaMajor -lt 21) {
            if ($isCiEnv) {
                throw "error: JDK 21+ (java, javac, jar) is required in CI for JsignNameLauncher.java live probe (detected major=$javaMajor)"
            }
            Write-Host "NOTE: JDK 21+ not on PATH (major=$javaMajor); skipped live JsignNameLauncher.java probe"
        } else {
            $stubRoot = Join-Path $testRoot 'jsign-stub'
            $stubSrcDir = Join-Path $stubRoot 'src\net\jsign'
            $stubClasses = Join-Path $stubRoot 'classes'
            $stubJar = Join-Path $stubRoot 'jsign-stub.jar'
            New-Item -ItemType Directory -Path $stubSrcDir -Force | Out-Null
            New-Item -ItemType Directory -Path $stubClasses -Force | Out-Null
            $stubJava = Join-Path $stubSrcDir 'JsignCLI.java'
            $stubCode = @'
package net.jsign;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

public final class JsignCLI {
    public static void main(String[] args) throws IOException {
        String outPath = System.getProperty("shanjie.stub.out");
        StringBuilder sb = new StringBuilder();
        for (String a : args) {
            for (int i = 0; i < a.length(); i++) {
                if (i > 0) {
                    sb.append(' ');
                }
                sb.append(String.format("%04x", (int) a.charAt(i)));
            }
            sb.append('\n');
        }
        Files.writeString(Path.of(outPath), sb.toString(), StandardCharsets.US_ASCII);
    }
}
'@
            [IO.File]::WriteAllText($stubJava, $stubCode, [Text.UTF8Encoding]::new($false))
            $global:LASTEXITCODE = 0
            $javacOut = @(& javac --release 21 -d $stubClasses $stubJava 2>&1)
            Assert-True ($LASTEXITCODE -eq 0) "javac compiled JsignCLI stub cleanly (exit $LASTEXITCODE): $($javacOut -join ' ')"
            $global:LASTEXITCODE = 0
            $jarOut = @(& jar cf $stubJar -C $stubClasses . 2>&1)
            Assert-True ($LASTEXITCODE -eq 0) "jar packaged jsign-stub.jar cleanly (exit $LASTEXITCODE): $($jarOut -join ' ')"

            function Invoke-LauncherProbe {
                param(
                    [AllowNull()][AllowEmptyString()][string]$EnvB64,
                    [bool]$SetEnv = $true,
                    [Parameter(Mandatory)][string[]]$ForwardedArgs,
                    [Parameter(Mandatory)][string]$OutFile
                )
                if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
                $afPath = Join-Path $cacheDirName ('probe-' + [Guid]::NewGuid().ToString('N') + '.args')
                $toks = [Collections.Generic.List[string]]::new()
                $toks.Add("-Dshanjie.stub.out=$OutFile")
                $toks.Add('-cp')
                $toks.Add($stubJar)
                $toks.Add('--source')
                $toks.Add('21')
                $toks.Add($resolvedLauncher)
                foreach ($fa in $ForwardedArgs) { $toks.Add($fa) }
                $lines = @($toks | ForEach-Object { Format-JavaArgFileToken -Token $_ })
                [IO.File]::WriteAllText($afPath, ($lines -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
                try {
                    if ($SetEnv) {
                        $env:WIN_SIGN_PROGRAM_NAME_B64 = $EnvB64
                    } else {
                        Remove-Item -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64 -ErrorAction SilentlyContinue
                    }
                    $global:LASTEXITCODE = 0
                    $out = @(& java "@$afPath" 2>&1)
                    $rc = $LASTEXITCODE
                    return [pscustomobject]@{ ExitCode = $rc; Output = (($out | ForEach-Object { "$_" }) -join "`n") }
                } finally {
                    Remove-Item -LiteralPath Env:WIN_SIGN_PROGRAM_NAME_B64 -ErrorAction SilentlyContinue
                    Remove-Item -LiteralPath $afPath -Force -ErrorAction SilentlyContinue
                }
            }

            # Positive probe: exact UTF-16 code points of zh-TW product name survive CP1252 intact.
            $posOut = Join-Path $stubRoot 'pos-out.txt'
            $posRes = Invoke-LauncherProbe -EnvB64 $ProductNameB64 -ForwardedArgs @('--storetype', 'CLOUDKMS', '--alias', $ValidThumb.ToUpperInvariant(), $fakePe) -OutFile $posOut
            Assert-True ($posRes.ExitCode -eq 0) "JsignNameLauncher positive probe exited 0 (got $($posRes.ExitCode): $($posRes.Output))"
            Assert-True (Test-Path -LiteralPath $posOut -PathType Leaf) 'JsignNameLauncher positive probe invoked JsignCLI stub'
            if (Test-Path -LiteralPath $posOut -PathType Leaf) {
                $stubLines = @([IO.File]::ReadAllLines($posOut))
                Assert-True ($stubLines.Count -eq 7) "JsignNameLauncher forwarded 7 args (got $($stubLines.Count))"
                Assert-True ($stubLines[0] -ceq '002d 002d 006e 0061 006d 0065') "JsignNameLauncher args[0] is --name (got $($stubLines[0]))"
                Assert-True ($stubLines[1] -ceq $ProductNameHex) "JsignNameLauncher args[1] exact UTF-16 hex is '$ProductNameHex' (got '$($stubLines[1])')"
                $wantArg2 = Format-Utf16HexCodeUnits -Value '--storetype'
                $wantArg6 = Format-Utf16HexCodeUnits -Value $fakePe
                Assert-True ($stubLines[2] -ceq $wantArg2 -and $stubLines[6] -ceq $wantArg6) 'JsignNameLauncher preserved remaining arguments verbatim'
            }

            # Negative env probes (every case must exit 2 and NOT execute stub).
            $b64U3000 = [Convert]::ToBase64String([Text.UTF8Encoding]::new($false).GetBytes([string][char]0x3000))
            $b64Rlo = [Convert]::ToBase64String([Text.UTF8Encoding]::new($false).GetBytes('a' + [char]0x202E + 'b'))
            $b64Ctrl = [Convert]::ToBase64String([Text.UTF8Encoding]::new($false).GetBytes("a`nb"))
            $b64Surrogate = [Convert]::ToBase64String([byte[]]@(0xF0, 0x9F, 0x98, 0x80))
            $b64LeadingHyphen = [Convert]::ToBase64String([Text.UTF8Encoding]::new($false).GetBytes('-evil'))
            $b64TooLong = [Convert]::ToBase64String([Text.UTF8Encoding]::new($false).GetBytes('A' * 129))
            $negEnvCases = @(
                @{ Label = 'missing-env'; SetEnv = $false; Val = $null },
                @{ Label = 'empty-env'; SetEnv = $true; Val = '' },
                @{ Label = 'unpadded-b64'; SetEnv = $true; Val = 'QQ' },
                @{ Label = 'nonzero-trailing-bits-b64'; SetEnv = $true; Val = 'QR==' },
                @{ Label = 'invalid-utf8'; SetEnv = $true; Val = '//4=' },
                @{ Label = 'U+3000-blank'; SetEnv = $true; Val = $b64U3000 },
                @{ Label = 'U+202E-RLO'; SetEnv = $true; Val = $b64Rlo },
                @{ Label = 'control-LF'; SetEnv = $true; Val = $b64Ctrl },
                @{ Label = 'surrogate-U+1F600'; SetEnv = $true; Val = $b64Surrogate },
                @{ Label = 'leading-hyphen'; SetEnv = $true; Val = $b64LeadingHyphen },
                @{ Label = 'len-129'; SetEnv = $true; Val = $b64TooLong }
            )
            foreach ($nc in $negEnvCases) {
                $negOut = Join-Path $stubRoot ("neg-env-$($nc.Label).txt")
                $res = Invoke-LauncherProbe -EnvB64 $nc.Val -SetEnv $nc.SetEnv -ForwardedArgs @('--storetype', 'CLOUDKMS', $fakePe) -OutFile $negOut
                Assert-True ($res.ExitCode -eq 2) "JsignNameLauncher rejects env $($nc.Label) with exit 2 (got $($res.ExitCode))"
                Assert-True (-not (Test-Path -LiteralPath $negOut)) "JsignNameLauncher did not invoke stub on env $($nc.Label)"
            }

            # Negative arg probes (SEC-NAME-04: --name, -n, --n, --na, --nam, --nam=x, --, -, non-flag subcommand).
            $negArgCases = @(
                @{ Label = 'dup-name'; Args = @('--storetype', 'CLOUDKMS', '--name', 'Evil', $fakePe) },
                @{ Label = 'short-n'; Args = @('--storetype', 'CLOUDKMS', '-n', 'Evil', $fakePe) },
                @{ Label = 'partial-n'; Args = @('--storetype', 'CLOUDKMS', '--n', 'Evil', $fakePe) },
                @{ Label = 'partial-na'; Args = @('--storetype', 'CLOUDKMS', '--na', 'Evil', $fakePe) },
                @{ Label = 'partial-nam'; Args = @('--storetype', 'CLOUDKMS', '--nam', 'Evil', $fakePe) },
                @{ Label = 'partial-nam-eq'; Args = @('--storetype', 'CLOUDKMS', '--nam=Evil', $fakePe) },
                @{ Label = 'double-dash'; Args = @('--storetype', 'CLOUDKMS', '--', $fakePe) },
                @{ Label = 'single-dash'; Args = @('--storetype', 'CLOUDKMS', '-', $fakePe) },
                @{ Label = 'subcommand-extract'; Args = @('extract', '--storetype', 'CLOUDKMS', $fakePe) }
            )
            foreach ($ac in $negArgCases) {
                $negOut = Join-Path $stubRoot ("neg-arg-$($ac.Label).txt")
                $res = Invoke-LauncherProbe -EnvB64 $ProductNameB64 -ForwardedArgs $ac.Args -OutFile $negOut
                Assert-True ($res.ExitCode -eq 2) "JsignNameLauncher rejects args $($ac.Label) with exit 2 (got $($res.ExitCode))"
                Assert-True (-not (Test-Path -LiteralPath $negOut)) "JsignNameLauncher did not invoke stub on args $($ac.Label)"
            }
        }

        # ---- 10. WIN-SIGN-NAME-1: Get-SpcSpOpusProgramNameFromCmsBytes pure ASN.1 DER tests (SEC-NAME-05, SEC-NAME-06, SEC-NAME-08) ----
        Write-Host '=== 10. SPC_SP_OPUS_INFO ASN.1 DER unit tests ==='
        # Re-dot-sourcing sign-windows.ps1 must be idempotent (SEC-NAME-08).
        . $SignScript
        $script:passed++

        function New-DerTlv {
            param(
                [Parameter(Mandatory)][byte]$Tag,
                [AllowEmptyCollection()][byte[]]$Value = @()
            )
            $len = $Value.Length
            [byte[]]$hdr = if ($len -lt 128) {
                [byte[]]@($Tag, [byte]$len)
            } elseif ($len -lt 256) {
                [byte[]]@($Tag, [byte]0x81, [byte]$len)
            } else {
                [byte[]]@($Tag, [byte]0x82, [byte](($len -shr 8) -band 0xFF), [byte]($len -band 0xFF))
            }
            $out = [byte[]]::new($hdr.Length + $len)
            [Buffer]::BlockCopy($hdr, 0, $out, 0, $hdr.Length)
            if ($len -gt 0) {
                [Buffer]::BlockCopy($Value, 0, $out, $hdr.Length, $len)
            }
            return ,$out
        }

        function Join-ByteArrays {
            param([Parameter(Mandatory)][object[]]$Arrays)
            $total = 0
            foreach ($a in $Arrays) { $total += ([byte[]]$a).Length }
            $res = [byte[]]::new($total)
            $pos = 0
            foreach ($a in $Arrays) {
                [byte[]]$b = $a
                if ($b.Length -gt 0) {
                    [Buffer]::BlockCopy($b, 0, $res, $pos, $b.Length)
                    $pos += $b.Length
                }
            }
            return ,$res
        }

        function New-TestSignedCmsBytes {
            param(
                [Parameter(Mandatory)][Security.Cryptography.X509Certificates.X509Certificate2]$Cert,
                [string]$ContentTypeOid = '1.3.6.1.4.1.311.2.1.4',
                [byte[][]]$SignedOpusValues = @(),
                [byte[][]]$UnsignedOpusValues = @(),
                [bool]$IncludeNestedSig = $false
            )
            Initialize-OpusAsn1Types
            $oid = [Security.Cryptography.Oid]::new($ContentTypeOid)
            $ci = [Security.Cryptography.Pkcs.ContentInfo]::new($oid, [byte[]]@(0x30, 0x00))
            $cms = [Security.Cryptography.Pkcs.SignedCms]::new($ci)
            $signer = [Security.Cryptography.Pkcs.CmsSigner]::new($Cert)
            $signer.DigestAlgorithm = [Security.Cryptography.Oid]::new('2.16.840.1.101.3.4.2.1')
            $signer.IncludeOption = [Security.Cryptography.X509Certificates.X509IncludeOption]::EndCertOnly
            foreach ($rawVal in $SignedOpusValues) {
                $null = $signer.SignedAttributes.Add([Security.Cryptography.AsnEncodedData]::new([Security.Cryptography.Oid]::new('1.3.6.1.4.1.311.2.1.12'), $rawVal))
            }
            foreach ($rawVal in $UnsignedOpusValues) {
                $null = $signer.UnsignedAttributes.Add([Security.Cryptography.AsnEncodedData]::new([Security.Cryptography.Oid]::new('1.3.6.1.4.1.311.2.1.12'), $rawVal))
            }
            if ($IncludeNestedSig) {
                $null = $signer.UnsignedAttributes.Add([Security.Cryptography.AsnEncodedData]::new([Security.Cryptography.Oid]::new('1.3.6.1.4.1.311.2.4.1'), [byte[]]@(0x30, 0x00)))
            }
            $cms.ComputeSignature($signer)
            return ,$cms.Encode()
        }

        # Ephemeral in-memory RSA 2048 cert (SEC-NAME-07: zero system certificate store mutation).
        $testRsa = [Security.Cryptography.RSA]::Create(2048)
        $testCert = $null
        try {
            $certReq = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
                'CN=ShanjieOfflineTestSigner',
                $testRsa,
                [Security.Cryptography.HashAlgorithmName]::SHA256,
                [Security.Cryptography.RSASignaturePadding]::Pkcs1
            )
            $ekuOids = [Security.Cryptography.OidCollection]::new()
            $null = $ekuOids.Add([Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.3'))
            $certReq.CertificateExtensions.Add([Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($ekuOids, $false))
            $nowUtc = [DateTimeOffset]::UtcNow
            $testCert = $certReq.CreateSelfSigned($nowUtc.AddMinutes(-5), $nowUtc.AddHours(1))
            $testThumb = $testCert.Thumbprint.ToUpperInvariant()

            $bmpBytes = [Text.Encoding]::BigEndianUnicode.GetBytes($ProductNameZh)
            $spcBmp = New-DerTlv -Tag 0x80 -Value $bmpBytes
            $progField = New-DerTlv -Tag 0xA0 -Value $spcBmp
            $opusBmp = New-DerTlv -Tag 0x30 -Value $progField

            $urlTlv = New-DerTlv -Tag 0x80 -Value ([Text.Encoding]::ASCII.GetBytes('https://example.invalid'))
            $moreField = New-DerTlv -Tag 0xA1 -Value $urlTlv
            $opusBmpAndMore = New-DerTlv -Tag 0x30 -Value (Join-ByteArrays -Arrays @($progField, $moreField))

            $spcIa5 = New-DerTlv -Tag 0x81 -Value ([Text.Encoding]::ASCII.GetBytes('Shanjie IME'))
            $opusIa5 = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value $spcIa5)

            # Positive CMS cases.
            $cmsPosBmp = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusBmp)
            $gotPosBmp = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsPosBmp -ExpectedThumbprint $testThumb
            Assert-True ($gotPosBmp -ceq $ProductNameZh) 'Get-SpcSpOpusProgramNameFromCmsBytes decodes DERBMPString zh-TW name'
            Test-AuthenticodeProgramName -ActualProgramName $gotPosBmp -ExpectedProgramName $ProductNameZh -FileLabel 'cms-bmp'
            $script:passed++

            $cmsPosMore = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusBmpAndMore)
            $gotPosMore = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsPosMore -ExpectedThumbprint $testThumb
            Assert-True ($gotPosMore -ceq $ProductNameZh) 'Get-SpcSpOpusProgramNameFromCmsBytes decodes [0] followed by [1] moreInfo'

            $cmsPosIa5 = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusIa5)
            $gotPosIa5 = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsPosIa5 -ExpectedThumbprint $testThumb
            Assert-True ($gotPosIa5 -ceq 'Shanjie IME') 'Get-SpcSpOpusProgramNameFromCmsBytes decodes IA5String ASCII name'

            # Negative CMS binding & structure cases (SEC-NAME-05, SEC-NAME-06).
            $cmsWrongContent = New-TestSignedCmsBytes -Cert $testCert -ContentTypeOid '1.2.840.113549.1.7.1' -SignedOpusValues @(,$opusBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsWrongContent -ExpectedThumbprint $testThumb } 'ContentType OID mismatch' 'rejects non-SPC_INDIRECT_DATA ContentType OID'

            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsPosBmp -ExpectedThumbprint 'FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF' } 'thumbprint mismatch' 'rejects mismatched leaf cert thumbprint'

            $cmsNested = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusBmp) -IncludeNestedSig $true
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsNested -ExpectedThumbprint $testThumb } 'nested signature' 'rejects szOID_NESTED_SIGNATURE (1.3.6.1.4.1.311.2.4.1)'

            $cmsMissingOpus = New-TestSignedCmsBytes -Cert $testCert
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsMissingOpus -ExpectedThumbprint $testThumb } 'expected exactly 1 SPC_SP_OPUS_INFO' 'rejects missing SPC_SP_OPUS_INFO'

            $cmsDupOpus = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @($opusBmp, $opusBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsDupOpus -ExpectedThumbprint $testThumb } 'expected exactly 1 value' 'rejects duplicate SPC_SP_OPUS_INFO values'

            $cmsUnsignedOnly = New-TestSignedCmsBytes -Cert $testCert -UnsignedOpusValues @(,$opusBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsUnsignedOnly -ExpectedThumbprint $testThumb } 'expected exactly 1 SPC_SP_OPUS_INFO' 'rejects SPC_SP_OPUS_INFO placed only in UnsignedAttributes'

            $opusWrongOrder = New-DerTlv -Tag 0x30 -Value (Join-ByteArrays -Arrays @($moreField, $progField))
            $cmsWrongOrder = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusWrongOrder)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsWrongOrder -ExpectedThumbprint $testThumb } 'before moreInfo' 'rejects [1] moreInfo appearing before [0] programName'

            $opusOuterPrimitive = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0x80 -Value $spcBmp)
            $cmsOuterPrimitive = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusOuterPrimitive)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsOuterPrimitive -ExpectedThumbprint $testThumb } 'disallowed tag' 'rejects non-constructed outer [0] tag'

            $opusInnerConstructed = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0xA0 -Value $bmpBytes))
            $cmsInnerConstructed = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusInnerConstructed)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsInnerConstructed -ExpectedThumbprint $testThumb } 'primitive context-specific' 'rejects constructed inner SpcString tag (0xA0)'

            $indefInner = Join-ByteArrays -Arrays @([byte[]]@(0xA0, 0x80), $spcBmp, [byte[]]@(0x00, 0x00))
            $opusIndefBer = New-DerTlv -Tag 0x30 -Value $indefInner
            $cmsIndefBer = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusIndefBer)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsIndefBer -ExpectedThumbprint $testThumb } 'DER|BER|encoded|indefinite|length' 'rejects indefinite-length BER encoding'

            $nonMinimalInner = Join-ByteArrays -Arrays @([byte[]]@(0xA0, 0x81, [byte]$spcBmp.Length), $spcBmp)
            $opusNonMinimal = New-DerTlv -Tag 0x30 -Value $nonMinimalInner
            $cmsNonMinimal = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusNonMinimal)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsNonMinimal -ExpectedThumbprint $testThumb } 'DER|BER|encoded|length' 'rejects non-minimal DER length encoding'

            $opusEmptyBmp = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0x80 -Value @()))
            $cmsEmptyBmp = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusEmptyBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsEmptyBmp -ExpectedThumbprint $testThumb } 'non-zero even' 'rejects empty BMPString'

            $opusOddBmp = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0x80 -Value ([byte[]]@(0x55, 0x84, 0x00))))
            $cmsOddBmp = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusOddBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsOddBmp -ExpectedThumbprint $testThumb } 'non-zero even' 'rejects odd-length BMPString'

            $opusNulBmp = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0x80 -Value (Join-ByteArrays -Arrays @($bmpBytes, [byte[]]@(0x00, 0x00)))))
            $cmsNulBmp = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusNulBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsNulBmp -ExpectedThumbprint $testThumb } 'surrogate or NUL' 'rejects BMPString containing U+0000 NUL'

            $opusSurrogateBmp = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0x80 -Value ([byte[]]@(0xD8, 0x3D, 0xDE, 0x00))))
            $cmsSurrogateBmp = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusSurrogateBmp)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsSurrogateBmp -ExpectedThumbprint $testThumb } 'surrogate or NUL' 'rejects BMPString containing UTF-16 surrogate'

            $opusTrailingInProg = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (Join-ByteArrays -Arrays @($spcBmp, [byte[]]@(0x05, 0x00))))
            $cmsTrailingInProg = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusTrailingInProg)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsTrailingInProg -ExpectedThumbprint $testThumb } 'trailing bytes' 'rejects trailing bytes inside programName [0]'

            $opusTrailingSeq = New-DerTlv -Tag 0x30 -Value (Join-ByteArrays -Arrays @($progField, [byte[]]@(0x05, 0x00)))
            $cmsTrailingSeq = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusTrailingSeq)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsTrailingSeq -ExpectedThumbprint $testThumb } 'disallowed tag' 'rejects unexpected trailing element inside outer SEQUENCE'

            $opusBadIa5 = New-DerTlv -Tag 0x30 -Value (New-DerTlv -Tag 0xA0 -Value (New-DerTlv -Tag 0x81 -Value ([byte[]]@(0x41, 0x80))))
            $cmsBadIa5 = New-TestSignedCmsBytes -Cert $testCert -SignedOpusValues @(,$opusBadIa5)
            Assert-Throws { $null = Get-SpcSpOpusProgramNameFromCmsBytes -CmsBytes $cmsBadIa5 -ExpectedThumbprint $testThumb } 'NUL or non-ASCII' 'rejects IA5String with non-ASCII byte'

            Assert-Throws {
                Test-AuthenticodeProgramName -ActualProgramName 'WrongName' -ExpectedProgramName $ProductNameZh -FileLabel 'cms-mismatch'
            } 'programName mismatch' 'Test-AuthenticodeProgramName rejects mismatched name'

            # ---- 11. WIN-SIGN-NAME-1: Windows real PE + MSI E2E test (SEC-NAME-07, SEC-NAME-11) ----
            Write-Host '=== 11. Windows real PE + MSI Authenticode SPC_SP_OPUS_INFO E2E ==='
            if ($IsWindows) {
                $certsBefore = @(Get-ChildItem -LiteralPath 'Cert:\CurrentUser\My' | ForEach-Object { $_.Thumbprint } | Sort-Object)
                $pfxPw = 'ShanjieTestPfx!' + [Guid]::NewGuid().ToString('N')
                $pfxPath = Join-Path $testRoot 'test-sign.pfx'
                [IO.File]::WriteAllBytes($pfxPath, $testCert.Export([Security.Cryptography.X509Certificates.X509ContentType]::Pfx, $pfxPw))

                $sysPeSrc = Join-Path $env:SystemRoot 'System32\where.exe'
                $peSigned = Join-Path $testRoot 'e2e-signed.exe'
                $peNoDesc = Join-Path $testRoot 'e2e-nodesc.exe'
                $msiSigned = Join-Path $testRoot 'e2e-signed.msi'
                Copy-Item -LiteralPath $sysPeSrc -Destination $peSigned -Force
                Copy-Item -LiteralPath $sysPeSrc -Destination $peNoDesc -Force
                [IO.File]::SetAttributes($peSigned, [IO.FileAttributes]::Normal)
                [IO.File]::SetAttributes($peNoDesc, [IO.FileAttributes]::Normal)

                # Build minimal valid .msi inside $testRoot using WindowsInstaller.Installer COM.
                $wiInstaller = $null
                $wiDb = $null
                $wiView = $null
                $wiIns = $null
                $wiSum = $null
                try {
                    $wiInstaller = New-Object -ComObject WindowsInstaller.Installer
                    $wiDb = $wiInstaller.GetType().InvokeMember('OpenDatabase', [Reflection.BindingFlags]::InvokeMethod, $null, $wiInstaller, [object[]]@([string]$msiSigned, [int]3))
                    $wiView = $wiDb.GetType().InvokeMember('OpenView', [Reflection.BindingFlags]::InvokeMethod, $null, $wiDb, [object[]]@('CREATE TABLE `Property` (`Property` CHAR(72) NOT NULL, `Value` LONGCHAR NOT NULL LOCALIZABLE PRIMARY KEY `Property`)'))
                    $null = $wiView.GetType().InvokeMember('Execute', [Reflection.BindingFlags]::InvokeMethod, $null, $wiView, $null)
                    $null = $wiView.GetType().InvokeMember('Close', [Reflection.BindingFlags]::InvokeMethod, $null, $wiView, $null)
                    $wiIns = $wiDb.GetType().InvokeMember('OpenView', [Reflection.BindingFlags]::InvokeMethod, $null, $wiDb, [object[]]@('INSERT INTO `Property` (`Property`, `Value`) VALUES (''ProductName'', ''Test'')'))
                    $null = $wiIns.GetType().InvokeMember('Execute', [Reflection.BindingFlags]::InvokeMethod, $null, $wiIns, $null)
                    $null = $wiIns.GetType().InvokeMember('Close', [Reflection.BindingFlags]::InvokeMethod, $null, $wiIns, $null)
                    $wiSum = $wiDb.GetType().InvokeMember('SummaryInformation', [Reflection.BindingFlags]::GetProperty, $null, $wiDb, [object[]]@([int]10))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]1, [int]1252))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]2, 'Installation Database'))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]3, 'Test'))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]4, 'Test'))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]7, 'x64;1033'))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]9, "{$([Guid]::NewGuid().ToString().ToUpperInvariant())}"))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]14, [int]500))
                    $null = $wiSum.GetType().InvokeMember('Property', [Reflection.BindingFlags]::SetProperty, $null, $wiSum, [object[]]@([int]15, [int]2))
                    $null = $wiSum.GetType().InvokeMember('Persist', [Reflection.BindingFlags]::InvokeMethod, $null, $wiSum, $null)
                    $null = $wiDb.GetType().InvokeMember('Commit', [Reflection.BindingFlags]::InvokeMethod, $null, $wiDb, $null)
                } finally {
                    foreach ($comObj in @($wiSum, $wiIns, $wiView, $wiDb, $wiInstaller)) {
                        if ($null -ne $comObj -and [Runtime.InteropServices.Marshal]::IsComObject($comObj)) {
                            $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($comObj)
                        }
                    }
                    [GC]::Collect()
                    [GC]::WaitForPendingFinalizers()
                }

                $stExe = Find-SignTool
                $global:LASTEXITCODE = 0
                $stPeOut = @(& $stExe sign /f $pfxPath /p $pfxPw /d $ProductNameZh /fd SHA256 $peSigned 2>&1)
                Assert-True ($LASTEXITCODE -eq 0) "signtool signed PE with /d zh-TW name (exit $LASTEXITCODE): $($stPeOut -join ' ')"

                $global:LASTEXITCODE = 0
                $stMsiOut = @(& $stExe sign /f $pfxPath /p $pfxPw /d $ProductNameZh /fd SHA256 $msiSigned 2>&1)
                Assert-True ($LASTEXITCODE -eq 0) "signtool signed MSI with /d zh-TW name (exit $LASTEXITCODE): $($stMsiOut -join ' ')"

                $global:LASTEXITCODE = 0
                $stNoDescOut = @(& $stExe sign /f $pfxPath /p $pfxPw /fd SHA256 $peNoDesc 2>&1)
                Assert-True ($LASTEXITCODE -eq 0) "signtool signed control PE without /d (exit $LASTEXITCODE): $($stNoDescOut -join ' ')"

                $gotPeName = Get-AuthenticodeProgramName -Path $peSigned -ExpectedThumbprint $testThumb
                Assert-True ($gotPeName -ceq $ProductNameZh) "Get-AuthenticodeProgramName on signed PE returned exact zh-TW name (got=[$(Format-Utf16HexCodeUnits -Value $gotPeName)], want=[$ProductNameHex])"
                Test-AuthenticodeProgramName -ActualProgramName $gotPeName -ExpectedProgramName $ProductNameZh -FileLabel $peSigned
                $script:passed++

                $gotMsiName = Get-AuthenticodeProgramName -Path $msiSigned -ExpectedThumbprint $testThumb
                Assert-True ($gotMsiName -ceq $ProductNameZh) "Get-AuthenticodeProgramName on signed MSI returned exact zh-TW name (got=[$(Format-Utf16HexCodeUnits -Value $gotMsiName)], want=[$ProductNameHex])"
                Test-AuthenticodeProgramName -ActualProgramName $gotMsiName -ExpectedProgramName $ProductNameZh -FileLabel $msiSigned
                $script:passed++

                Assert-Throws {
                    $null = Get-AuthenticodeProgramName -Path $peNoDesc -ExpectedThumbprint $testThumb
                } 'SPC_SP_OPUS_INFO|programName' 'Get-AuthenticodeProgramName rejects signed PE missing /d programName'

                Assert-Throws {
                    $null = Get-AuthenticodeProgramName -Path $peSigned -ExpectedThumbprint 'FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF'
                } 'thumbprint mismatch' 'Get-AuthenticodeProgramName rejects wrong ExpectedThumbprint on real PE'

                $certsAfter = @(Get-ChildItem -LiteralPath 'Cert:\CurrentUser\My' | ForEach-Object { $_.Thumbprint } | Sort-Object)
                Assert-True (($certsBefore -join ',') -ceq ($certsAfter -join ',')) 'Windows E2E test added zero certificates to Cert:\CurrentUser\My'
            } else {
                Write-Host 'NOTE: non-Windows host; skipped real PE+MSI CryptQueryObject E2E test'
            }
        } finally {
            if ($null -ne $testCert) { $testCert.Dispose() }
            if ($null -ne $testRsa) { $testRsa.Dispose() }
        }
    } finally {
        if (Test-Path -LiteralPath $testRoot) {
            Remove-Item -LiteralPath $testRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
} finally {
    Clear-SigningEnvironment
    Remove-Item Env:WIN_SIGN_CERT_SHA1, Env:WIN_SIGN_STORETYPE, Env:WIN_SIGN_TSA_URLS -ErrorAction SilentlyContinue
}

Write-Host "test-sign-windows: $($script:passed) passed, $($script:failed) failed"
if ($script:failed -ne 0) {
    exit 1
}
exit 0
