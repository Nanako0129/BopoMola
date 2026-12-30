#Requires -Version 7
<#
Checks a built installer against the installer contract: decompiles it with WiX's dark.exe (-sras: every action with its sequence number;
-x: the installed files and the Binary table extracted) and reads that XML, then the extracted files with dumpbin. Prints every row it
reads, one line per finding, and exits 1 when anything differs. Every failure line starts with "FAIL [<area>]" so a broken copy can be
matched to the place it was broken (ci.yml's windows-msi job builds nineteen broken copies and the test package T and expects each to fail).

  check-msi.ps1 -Msi <file.msi> [-Arch x64|arm64] [-Work <dir>]

The expected tables below are the ones of windows/installer/shanjie.wxs: change both together. Runs in PowerShell 7 on Windows with WiX 3
under %WIX% and Visual Studio's dumpbin.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Msi,
    [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
    [string]$Work
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Msi = (Resolve-Path $Msi).Path
if (-not $Work) { $Work = "$Msi.check" }
# dark writes the extraction folder into each Source as given: a relative -Work gave relative paths (first CI runs), so always pass a full one
$Work = [IO.Path]::GetFullPath($Work)
if (Test-Path -LiteralPath $Work) { Remove-Item -LiteralPath $Work -Recurse -Force }
New-Item -ItemType Directory -Force $Work | Out-Null

$script:failures = [Collections.Generic.List[string]]::new()
function Fail([string]$Area, [string]$Message) {
    $line = "FAIL [$Area] $Message"
    $script:failures.Add($line)
    Write-Host $line
}
function Section([string]$Title) { Write-Host ''; Write-Host "==== $Title" }

# ---- tools ----
if (-not $env:WIX) { throw 'WIX is not set' }
$dark = Join-Path $env:WIX 'bin\dark.exe'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$dumpbin = @(& $vswhere -latest -products '*' -find 'VC/Tools/MSVC/**/bin/Hostx64/x64/dumpbin.exe') | Select-Object -First 1
if (-not $dumpbin) { throw 'dumpbin.exe not found' }
function Invoke-Dumpbin([string]$Option, [string]$Path) {
    $o = & $dumpbin -nologo $Option $Path
    if ($LASTEXITCODE -ne 0) { throw "dumpbin $Option $Path exited with $LASTEXITCODE" }
    @($o | ForEach-Object { $_.TrimEnd("`r") })
}

# ---- decompile ----
$x = Join-Path $Work 'x'
$wxs = Join-Path $Work 'decompiled.wxs'
New-Item -ItemType Directory -Force $x | Out-Null
& $dark -nologo -sras -x $x $Msi $wxs
if ($LASTEXITCODE -ne 0) { throw "dark exited with $LASTEXITCODE" }
[xml]$doc = [IO.File]::ReadAllText($wxs)
$ns = [Xml.XmlNamespaceManager]::new($doc.NameTable)
$ns.AddNamespace('w', 'http://schemas.microsoft.com/wix/2006/wi')
function Nodes([string]$XPath, [Xml.XmlNode]$From = $doc) { @($From.SelectNodes($XPath, $ns)) }
function Attr([Xml.XmlNode]$Node, [string]$Name) { $a = $Node.Attributes[$Name]; if ($a) { $a.Value } else { $null } }
function Extracted([Xml.XmlNode]$Node) {
    $src = Attr $Node 'Source'
    if (-not $src) { $src = Attr $Node 'SourceFile' }
    if (-not $src) { return $null }
    # dark -x writes absolute paths into Source (first CI run); a relative SourceDir\ path is joined to the extraction folder
    if ([IO.Path]::IsPathRooted($src)) { return $src }
    Join-Path $x ($src -replace '^SourceDir\\', '')
}

Section 'CustomAction'
Nodes '//w:CustomAction' | ForEach-Object { Write-Host $_.OuterXml }
foreach ($seq in 'InstallExecuteSequence', 'InstallUISequence', 'AdminExecuteSequence', 'AdminUISequence', 'AdvertiseExecuteSequence') {
    Section $seq
    Nodes "//w:$seq/*" | Sort-Object { [int](Attr $_ 'Sequence') } | ForEach-Object { Write-Host $_.OuterXml }
}
Section 'Dialogs (id, then controls with their events and conditions)'
foreach ($d in Nodes '//w:Dialog') {
    Write-Host "Dialog $(Attr $d 'Id')"
    foreach ($c in Nodes 'w:Control' $d) {
        $inner = @(Nodes 'w:Publish|w:Condition' $c | ForEach-Object { $_.OuterXml }) -join ' '
        Write-Host "  Control $(Attr $c 'Id') Type=$(Attr $c 'Type') $inner"
    }
}
Nodes '//w:Publish[@Dialog]' | ForEach-Object { Write-Host $_.OuterXml }
Section 'Property'
Nodes '//w:Property' | ForEach-Object { Write-Host $_.OuterXml }
Section 'LaunchCondition'
Nodes '/w:Wix/w:Product/w:Condition' | ForEach-Object { Write-Host $_.OuterXml }
Section 'Registry'
Nodes '//w:RegistryKey|//w:RegistryValue|//w:RemoveRegistryKey|//w:RemoveRegistryValue' | ForEach-Object { Write-Host $_.OuterXml }
Section 'Binary'
Nodes '//w:Binary' | ForEach-Object { Write-Host $_.OuterXml }
Section 'Upgrade'
Nodes '//w:Upgrade' | ForEach-Object { Write-Host $_.OuterXml }
Section 'Package'
$pkgNodes = @(Nodes '/w:Wix/w:Product/w:Package')
if ($pkgNodes.Count -ne 1) {
    Fail 'Package' "expected 1 Package element, found $($pkgNodes.Count)"
} else {
    $pkg = $pkgNodes[0]
    Write-Host $pkg.OuterXml
    $plat = Attr $pkg 'Platforms'
    if (-not $plat) { $plat = Attr $pkg 'Platform' }
    $pkgScope = Attr $pkg 'InstallScope'
    $pkgPriv = Attr $pkg 'InstallPrivileges'
    # WiX 3.14 dark.exe omits Platforms/Platform on ARM64 MSIs, so read the authoritative Summary Information Stream PID_TEMPLATE (Property 7) via COM.
    $installer = $null
    $db = $null
    $summary = $null
    $tpl = ''
    try {
        $installer = New-Object -ComObject WindowsInstaller.Installer
        $db = $installer.GetType().InvokeMember('OpenDatabase', [Reflection.BindingFlags]::InvokeMethod, $null, $installer, [object[]]@([string]$Msi, [int]0))
        $summary = $db.GetType().InvokeMember('SummaryInformation', [Reflection.BindingFlags]::GetProperty, $null, $db, [object[]]@([int]0))
        $tplRaw = $summary.GetType().InvokeMember('Property', [Reflection.BindingFlags]::GetProperty, $null, $summary, [object[]]@([int]7))
        if ($null -ne $tplRaw) { $tpl = [string]$tplRaw }
    } finally {
        if ($null -ne $summary -and [Runtime.InteropServices.Marshal]::IsComObject($summary)) { $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($summary) }
        if ($null -ne $db -and [Runtime.InteropServices.Marshal]::IsComObject($db)) { $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($db) }
        if ($null -ne $installer -and [Runtime.InteropServices.Marshal]::IsComObject($installer)) { $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer) }
    }
    Write-Host "  PID_TEMPLATE=$tpl"
    $tplParts = @($tpl -split ';', 2)
    $tplPlat = $tplParts[0].Trim()
    $tplLang = if ($tplParts.Count -ge 2) { $tplParts[1].Trim() } else { '' }
    $expectedTplPlat = if ($Arch -eq 'arm64') { 'Arm64' } else { 'x64' }
    if ($tplPlat -ine $expectedTplPlat) {
        Fail 'Arch' "MSI SummaryInformation PID_TEMPLATE platform is '$tplPlat' (raw '$tpl'), expected '$Arch'"
    }
    if ($tplLang -cne '1028') {
        Fail 'Package' "MSI SummaryInformation PID_TEMPLATE language is '$tplLang' (raw '$tpl'), expected '1028'"
    }
    if ($plat -and $plat -cne $Arch) { Fail 'Arch' "Package Platforms/Platform is '$plat', expected '$Arch'" }
    if ($null -ne $pkgScope -and $pkgScope -cne 'perMachine') { Fail 'Package' "InstallScope is '$pkgScope', expected absent or 'perMachine'" }
    # WiX 3.14 dark.exe omits InstallPrivileges when WordCount bit 3 is 0 (default elevated) and emits InstallPrivileges="limited" when bit 3 is 1.
    if ($null -ne $pkgPriv -and $pkgPriv -cne 'elevated') { Fail 'Package' "InstallPrivileges is '$pkgPriv', expected absent or 'elevated'" }
}

Section 'Directory'
$allDirs = @(Nodes '//w:Directory')
$allDirs | ForEach-Object {
    $parentId = if ($_.ParentNode.LocalName -eq 'Directory') { Attr $_.ParentNode 'Id' } else { '(root)' }
    Write-Host "  $(Attr $_ 'Id')  Parent=$parentId  Name=$(Attr $_ 'Name')"
}
$expectedDirs = [Collections.Specialized.OrderedDictionary]::new([StringComparer]::Ordinal)
$expectedDirs.Add('TARGETDIR',            @{ Parent = $null;                  Name = 'SourceDir'; ExactName = $true })
$expectedDirs.Add('ProgramFiles64Folder', @{ Parent = 'TARGETDIR';            Name = '.';         ExactName = $false })
$expectedDirs.Add('ProgramMenuFolder',    @{ Parent = 'TARGETDIR';            Name = '.';         ExactName = $false })
$expectedDirs.Add('InstallDir',           @{ Parent = 'ProgramFiles64Folder'; Name = 'Shanjie';   ExactName = $true })
$expectedDirs.Add('DataDir',              @{ Parent = 'InstallDir';           Name = 'data';      ExactName = $true })
$expectedDirs.Add('LexiconDir',           @{ Parent = 'DataDir';              Name = 'lexicon';   ExactName = $true })
$expectedDirs.Add('PacksDir',             @{ Parent = 'DataDir';              Name = 'packs';     ExactName = $true })
$expectedDirs.Add('LmDir',                @{ Parent = 'DataDir';              Name = 'lm';        ExactName = $true })
$expectedDirs.Add('OpenccDir',            @{ Parent = 'DataDir';              Name = 'opencc';    ExactName = $true })
$expectedDirs.Add('LicensesDir',          @{ Parent = 'InstallDir';           Name = 'LICENSES';  ExactName = $true })
$seenDirs = [Collections.Generic.Dictionary[string, Xml.XmlNode]]::new([StringComparer]::Ordinal)
$winuiDirIds = [Collections.Generic.List[string]]::new()
foreach ($d in $allDirs) {
    $id = Attr $d 'Id'
    if (-not $id) { Fail 'Directory' "Directory without Id: $($d.OuterXml)"; continue }
    if ($seenDirs.ContainsKey($id)) { Fail 'Directory' "duplicate Directory Id '$id'"; continue }
    $seenDirs[$id] = $d
    if (-not $expectedDirs.Contains($id)) {
        if ($id -cnotmatch '[a-z]') {
            Fail 'Directory' "unexpected Directory '$id' has no lower-case letter (public property)"
            continue
        }
        $allowedWinuiDirAttrs = @('Id', 'Name', 'ShortName')
        foreach ($a in $d.Attributes) {
            if ($allowedWinuiDirAttrs -cnotcontains $a.Name) {
                Fail 'Directory' "WinUI Directory '$id' has unexpected attribute '$($a.Name)'='$($a.Value)'"
            }
        }
        $segs = [Collections.Generic.List[string]]::new()
        $cur = $d
        $underInstallDir = $false
        while ($null -ne $cur -and $cur.LocalName -eq 'Directory') {
            $curId = Attr $cur 'Id'
            if ($curId -ceq 'InstallDir') {
                $underInstallDir = $true
                break
            }
            $curName = Attr $cur 'Name'
            if (-not $curName -or $curName -eq '.' -or $curName -eq '..' -or $curName -match '[\\/]') {
                $segs.Clear()
                break
            }
            $segs.Insert(0, $curName)
            $cur = $cur.ParentNode
        }
        if (-not $underInstallDir -or $segs.Count -eq 0) {
            Fail 'Directory' "unexpected Directory '$id' (Name='$(Attr $d 'Name')') outside InstallDir WinUI subtree"
            continue
        }
        $relDir = $segs -join '\'
        if ($relDir -inotmatch '^(zh-TW|zh-Hant|en-US|Microsoft\.UI\.Xaml(\\[A-Za-z0-9_.-]+)*)$') {
            Fail 'Directory' "unexpected Directory '$id' at '$relDir' (not in WinUI 3 allowlist: zh-TW, zh-Hant, en-US, Microsoft.UI.Xaml)"
            continue
        }
        $winuiDirIds.Add($id)
        continue
    }
    $spec = $expectedDirs[$id]
    $parentId = if ($d.ParentNode.LocalName -eq 'Directory') { Attr $d.ParentNode 'Id' } else { $null }
    if ($parentId -cne $spec.Parent) {
        Fail 'Directory' "Directory '$id' has parent '$parentId', expected '$($spec.Parent)'"
    }
    $name = Attr $d 'Name'
    if ($spec.ExactName) {
        if ($name -cne $spec.Name) {
            Fail 'Directory' "Directory '$id' has Name '$name', expected '$($spec.Name)'"
        }
    } else {
        if ($null -ne $name -and $name -cne '.') {
            Fail 'Directory' "Directory '$id' has Name '$name', expected absent or '.'"
        }
        $allowedDirAttrs = @('Id', 'Name')
        foreach ($a in $d.Attributes) {
            if ($allowedDirAttrs -cnotcontains $a.Name) {
                Fail 'Directory' "Directory '$id' has unexpected attribute '$($a.Name)'='$($a.Value)'"
            }
        }
    }
}
foreach ($id in $expectedDirs.Keys) {
    if (-not $seenDirs.ContainsKey($id)) {
        Fail 'Directory' "missing expected Directory '$id'"
    }
}
if ($seenDirs.ContainsKey('ProgramMenuFolder')) {
    $pmf = $seenDirs['ProgramMenuFolder']
    $pmfChildDirs = @(Nodes 'w:Directory' $pmf)
    $pmfChildComps = @(Nodes 'w:Component' $pmf)
    if ($pmfChildDirs.Count -gt 0) {
        Fail 'Directory' "ProgramMenuFolder has $($pmfChildDirs.Count) child Directory element(s)"
    }
    if ($pmfChildComps.Count -gt 0) {
        Fail 'Directory' "ProgramMenuFolder has $($pmfChildComps.Count) child Component element(s)"
    }
}

Section 'Files (id, install path, extracted as)'

# ---- the install folder and the files ----
$installId = $null
if ($seenDirs.ContainsKey('InstallDir')) {
    $installId = Attr $seenDirs['InstallDir'] 'Id'
    if ($installId -cnotmatch '[a-z]') { Fail 'Directory' "the install folder's id $installId has no lower-case letter (a public property can be set from the command line)" }
}
$expectedFiles = @(
    'shanjie_tip.dll', 'shanjie-host.exe', 'shanjie-settings.exe', 'shanjie-maintain.exe', 'LICENSE', 'data\models.tsv',
    'data\lexicon\bopomola-data.txt', 'data\lexicon\overlay-add.tsv', 'data\lexicon\sandhi-add.tsv', 'data\lexicon\names-add.tsv', 'data\lexicon\lexicon-core.sjlx', 'data\lexicon\predidx-core.sjpi', 'data\lexicon\packs-default.sjpk', 'data\lexicon\load-derived.sjld', 'data\lexicon\demote.tsv',
    'data\lexicon\variant-order.tsv', 'data\lexicon\std-exempt.tsv', 'data\lexicon\rerank-protect.tsv', 'data\lexicon\word-boost.tsv', 'data\lexicon\digits.tsv', 'data\lexicon\english.tsv', 'data\lexicon\english-auto.sjea', 'data\lexicon\mixed-words.tsv', 'data\lexicon\chewing-symbols.dat',
    'data\packs\acg-add.tsv', 'data\packs\acg-sources.tsv', 'data\packs\acg.json',
    'data\packs\quotes-add.tsv', 'data\packs\quotes.json',
    'data\packs\it-add.tsv', 'data\packs\it-sources.tsv', 'data\packs\it.json',
    'data\packs\meme-add.tsv', 'data\packs\meme-sources.tsv', 'data\packs\meme.json',
    'data\packs\beauty-add.tsv', 'data\packs\beauty-sources.tsv', 'data\packs\beauty.json',
    'data\packs\medical-add.tsv', 'data\packs\medical-boost.tsv', 'data\packs\medical-protect.tsv', 'data\packs\medical-sources.tsv', 'data\packs\medical.json',
    'data\packs\legal-add.tsv', 'data\packs\legal-boost.tsv', 'data\packs\legal-protect.tsv', 'data\packs\legal-sources.tsv', 'data\packs\legal.json',
    'data\packs\astro-add.tsv', 'data\packs\astro-boost.tsv', 'data\packs\astro-protect.tsv', 'data\packs\astro-sources.tsv', 'data\packs\astro.json',
    'data\packs\acgmeme-add.tsv', 'data\packs\acgmeme.json',
    'data\lm\bigram.sjlm', 'data\lm\classes.sjc', 'data\lm\kn.sjkn', 'data\lm\trigram.sjt3', 'data\lm\tinylm.sjtl',
    'data\opencc\TSCharacters.txt', 'data\opencc\TSPhrases.txt',
    'LICENSES\McBopomofo-MIT.txt', 'LICENSES\data.md', 'LICENSES\name-suggestion-index-BSD-3-Clause.txt',
    'LICENSES\ESDB-Copyright.txt', 'LICENSES\Linguist-MIT.txt', 'LICENSES\Homebrew-BSD-2-Clause.txt', 'LICENSES\GoogleBooksNgram-CC-BY-3.0.txt',
    'LICENSES\MOE-dict-revised-terms.txt', 'LICENSES\MOE-dict-concised-terms.txt',
    'LICENSES\CC-BY-SA-4.0-attribution.txt', 'LICENSES\OpenCC-Apache-2.0.txt', 'LICENSES\libchewing-data-CC-BY-4.0.txt', 'LICENSES\NotoSerifTC-OFL-1.1.txt'
)
$expectedFiles = @('shanjie_tip32.dll') + $expectedFiles
$files = @{}
foreach ($f in Nodes '//w:File') {
    $dirs = [Collections.Generic.List[Xml.XmlNode]]::new()
    for ($p = $f.ParentNode; $p -is [Xml.XmlElement]; $p = $p.ParentNode) { if ($p.LocalName -eq 'Directory') { $dirs.Insert(0, $p) } }
    $at = -1
    for ($i = 0; $i -lt $dirs.Count; $i++) { if ($installId -and (Attr $dirs[$i] 'Id') -ceq $installId) { $at = $i } }
    $name = Attr $f 'Name'
    if ($at -lt 0) { Fail 'Files' "file $(Attr $f 'Id') ($name) is outside the install folder"; continue }
    $rel = (@($dirs | Select-Object -Skip ($at + 1) | ForEach-Object { Attr $_ 'Name' }) + $name) -join '\'
    $path = Extracted $f
    Write-Host "$(Attr $f 'Id')  $rel  <-  $path"
    if ($files.ContainsKey($rel)) { Fail 'Files' "$rel is listed twice" }
    $files[$rel] = $path
    if ($null -ne (Attr $f 'SelfRegCost')) { Fail 'SelfReg' "$rel has SelfRegCost" }
}
foreach ($e in $expectedFiles) { if (-not $files.ContainsKey($e)) { Fail 'Files' "missing $e" } }
$winuiFiles = [Collections.Generic.List[string]]::new()
foreach ($k in ($files.Keys | Sort-Object)) {
    if ($expectedFiles -contains $k) { continue }
    $inWinuiRoot = ($k -notlike '*\*')
    $inWinuiDir = ($k -ilike 'zh-TW\*' -or $k -ilike 'zh-Hant\*' -or $k -ilike 'en-US\*' -or $k -ilike 'Microsoft.UI.Xaml\*')
    if (-not $inWinuiRoot -and -not $inWinuiDir) {
        Fail 'Files' "not in the list: $k"
        continue
    }
    $leafLower = (Split-Path -Leaf $k).ToLowerInvariant()
    if ($leafLower -eq 'shanjie_tip32.dll') {
        Fail 'Files' "shanjie_tip32.dll is only allowed at InstallDir root (found: $k)"
        continue
    }
    if ($leafLower -eq 'onnxruntime.dll' -or $leafLower -eq 'directml.dll' -or
        $leafLower -like '*widgets*' -or $leafLower -like '*appsdk.ai*' -or $leafLower -like '*windowsappsdk.ai*' -or
        $leafLower -like '*.pdb' -or $leafLower -like '*.lib' -or $leafLower -like '*.exp' -or
        $leafLower -like '*.ilk' -or $leafLower -like '*.pri.xml' -or $leafLower -like '*.recipe' -or
        $leafLower -like '*.lastcodeanalysissucceeded') {
        Fail 'Files' "forbidden non-modular or debug file in MSI: $k"
        continue
    }
    $winuiFiles.Add($k)
}
foreach ($k in @($files.Keys)) { if (-not $files[$k] -or -not (Test-Path -LiteralPath $files[$k] -PathType Leaf)) { Fail 'Files' "$k was not extracted"; $files.Remove($k) } }
Write-Host "WinUI payload files: $($winuiFiles.Count)"
if ($winuiFiles.Count -eq 0) {
    Fail 'Files' 'missing WinUI 3 payload files'
} else {
    if (-not $files.ContainsKey('Microsoft.UI.Xaml.dll')) {
        Fail 'Files' 'missing WinUI 3 core runtime Microsoft.UI.Xaml.dll'
    } elseif ((Get-Item -LiteralPath $files['Microsoft.UI.Xaml.dll']).Length -le 0) {
        Fail 'Files' 'Microsoft.UI.Xaml.dll is empty'
    }
    if (-not $files.ContainsKey('shanjie-settings.pri')) {
        Fail 'Files' 'missing unpackaged WinUI 3 merged PRI file shanjie-settings.pri'
    } elseif ((Get-Item -LiteralPath $files['shanjie-settings.pri']).Length -le 0) {
        Fail 'Files' 'shanjie-settings.pri is empty'
    }
    if (@($winuiFiles | Where-Object { $_ -ilike 'zh-TW\*' }).Count -lt 1) {
        Fail 'Files' 'missing zh-TW WinUI 3 resource files'
    }
}

# The English table's source notices are the committed files, byte for byte (docs/spec/english-mixed.md §16.5).
Section 'English table notices'
foreach ($n in 'ESDB-Copyright.txt', 'Linguist-MIT.txt', 'Homebrew-BSD-2-Clause.txt', 'GoogleBooksNgram-CC-BY-3.0.txt') {
    $rel = "LICENSES\$n"
    if (-not $files.ContainsKey($rel)) { continue }
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $Repo $rel)).Hash
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files[$rel]).Hash
    if ($got -ne $want) { Fail 'Notices' "$rel differs from the committed file" }
}

# The acgmeme pack files (MEME9-S3) are the committed files: same SHA-256 and the same byte count.
Section 'acgmeme pack files'
foreach ($rel in 'data\packs\acgmeme-add.tsv', 'data\packs\acgmeme.json') {
    if (-not $files.ContainsKey($rel)) { continue }
    $repoFile = Join-Path $Repo $rel
    if (-not (Test-Path -LiteralPath $repoFile -PathType Leaf)) { Fail 'Files' "missing repository $rel"; continue }
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $repoFile).Hash.ToLowerInvariant()
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files[$rel]).Hash.ToLowerInvariant()
    $wantLen = (Get-Item -LiteralPath $repoFile).Length
    $gotLen = (Get-Item -LiteralPath $files[$rel]).Length
    Write-Host "$got  $rel ($gotLen bytes; repo $want, $wantLen bytes)"
    if ($got -ne $want) { Fail 'Files' "$rel has SHA-256 $got, the repository file has $want" }
    if ($gotLen -ne $wantLen) { Fail 'Files' "$rel has $gotLen bytes, the repository file has $wantLen" }
}

# The symbol menu data and its CC BY 4.0 license text (SYMBOL-MENU-1, SEC-SM-06) match the committed files byte for byte.
Section 'Symbol menu data and license'
foreach ($rel in 'data\lexicon\chewing-symbols.dat', 'LICENSES\libchewing-data-CC-BY-4.0.txt') {
    if (-not $files.ContainsKey($rel)) { continue }
    $repoFile = Join-Path $Repo $rel
    if (-not (Test-Path -LiteralPath $repoFile -PathType Leaf)) { Fail 'Files' "missing repository $rel"; continue }
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $repoFile).Hash.ToLowerInvariant()
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files[$rel]).Hash.ToLowerInvariant()
    $wantLen = (Get-Item -LiteralPath $repoFile).Length
    $gotLen = (Get-Item -LiteralPath $files[$rel]).Length
    Write-Host "$got  $rel ($gotLen bytes; repo $want, $wantLen bytes)"
    if ($got -ne $want) { Fail 'Files' "$rel has SHA-256 $got, the repository file has $want" }
    if ($gotLen -ne $wantLen) { Fail 'Files' "$rel has $gotLen bytes, the repository file has $wantLen" }
}

# The models equal data/*.sha256.
$hashFiles = @{
    'data\lm\bigram.sjlm' = 'bigram.sjlm'; 'data\lm\classes.sjc' = 'classes.sjc'; 'data\lm\kn.sjkn' = 'kn.sjkn'; 'data\lm\trigram.sjt3' = 'trigram.sjt3'
    'data\lm\tinylm.sjtl' = 'tinylm.sjtl'
}
Section 'Model hashes'
foreach ($rel in $hashFiles.Keys) {
    $want = ([IO.File]::ReadAllText((Join-Path $Repo "data\$($hashFiles[$rel]).sha256")).Trim() -split '\s+')[0].ToLowerInvariant()
    if (-not $files.ContainsKey($rel)) { continue }
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files[$rel]).Hash.ToLowerInvariant()
    Write-Host "$got  $rel (want $want)"
    if ($got -ne $want) { Fail 'Files' "$rel has SHA-256 $got, data/$($hashFiles[$rel]).sha256 says $want" }
}

# OpenCC tables match data\opencc\SHA256SUMS (both extracted MSI files and repo files) and LICENSES\OpenCC-Apache-2.0.txt matches repo byte for byte.
Section 'OpenCC tables and license'
$openccSumsPath = Join-Path $Repo 'data\opencc\SHA256SUMS'
if (-not (Test-Path -LiteralPath $openccSumsPath -PathType Leaf)) {
    Fail 'Files' 'missing repository data\opencc\SHA256SUMS'
} else {
    $sumLines = @([IO.File]::ReadAllLines($openccSumsPath))
    $openccExpected = @{}
    if ($sumLines.Count -ne 2) {
        Fail 'Files' "data\opencc\SHA256SUMS has $($sumLines.Count) line(s), expected exactly 2"
    }
    foreach ($line in $sumLines) {
        if ($line -cmatch '^([0-9a-f]{64})  (TSPhrases\.txt|TSCharacters\.txt)$') {
            $hashHex = $Matches[1]
            $fileName = $Matches[2]
            if ($openccExpected.ContainsKey($fileName)) {
                Fail 'Files' "data\opencc\SHA256SUMS lists $fileName more than once"
            } else {
                $openccExpected[$fileName] = $hashHex
            }
        } else {
            Fail 'Files' "data\opencc\SHA256SUMS malformed line: $line"
        }
    }
    foreach ($reqOpencc in 'TSPhrases.txt', 'TSCharacters.txt') {
        if (-not $openccExpected.ContainsKey($reqOpencc)) {
            Fail 'Files' "data\opencc\SHA256SUMS missing entry for $reqOpencc"
            continue
        }
        $want = $openccExpected[$reqOpencc]
        $repoFile = Join-Path $Repo "data\opencc\$reqOpencc"
        if (-not (Test-Path -LiteralPath $repoFile -PathType Leaf)) {
            Fail 'Files' "missing repository data\opencc\$reqOpencc"
        } else {
            $repoGot = (Get-FileHash -Algorithm SHA256 -LiteralPath $repoFile).Hash.ToLowerInvariant()
            Write-Host "$repoGot  repo:data\opencc\$reqOpencc (want $want)"
            if ($repoGot -ne $want) {
                Fail 'Files' "repo data\opencc\$reqOpencc has SHA-256 $repoGot, data\opencc\SHA256SUMS says $want"
            }
        }
        $rel = "data\opencc\$reqOpencc"
        if ($files.ContainsKey($rel)) {
            $msiGot = (Get-FileHash -Algorithm SHA256 -LiteralPath $files[$rel]).Hash.ToLowerInvariant()
            Write-Host "$msiGot  $rel (want $want)"
            if ($msiGot -ne $want) {
                Fail 'Files' "$rel has SHA-256 $msiGot, data\opencc\SHA256SUMS says $want"
            }
        }
    }
}
if ($files.ContainsKey('LICENSES\OpenCC-Apache-2.0.txt')) {
    $wantLic = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $Repo 'LICENSES\OpenCC-Apache-2.0.txt')).Hash.ToLowerInvariant()
    $gotLic = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['LICENSES\OpenCC-Apache-2.0.txt']).Hash.ToLowerInvariant()
    Write-Host "$gotLic  LICENSES\OpenCC-Apache-2.0.txt (repo $wantLic)"
    if ($gotLic -ne $wantLic) {
        Fail 'Files' 'LICENSES\OpenCC-Apache-2.0.txt differs from repository LICENSES\OpenCC-Apache-2.0.txt'
    }
}

Section 'Noto Serif TC license'
if ($files.ContainsKey('LICENSES\NotoSerifTC-OFL-1.1.txt')) {
    $repoOfl = Join-Path $Repo 'LICENSES\NotoSerifTC-OFL-1.1.txt'
    if (-not (Test-Path -LiteralPath $repoOfl -PathType Leaf)) {
        Fail 'Files' 'missing repository LICENSES\NotoSerifTC-OFL-1.1.txt'
    } else {
        $wantOfl = (Get-FileHash -Algorithm SHA256 -LiteralPath $repoOfl).Hash.ToLowerInvariant()
        $gotOfl = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['LICENSES\NotoSerifTC-OFL-1.1.txt']).Hash.ToLowerInvariant()
        Write-Host "$gotOfl  LICENSES\NotoSerifTC-OFL-1.1.txt (repo $wantOfl)"
        if ($gotOfl -ne $wantOfl) {
            Fail 'Files' 'LICENSES\NotoSerifTC-OFL-1.1.txt differs from repository LICENSES\NotoSerifTC-OFL-1.1.txt'
        }
    }
}

# data\models.tsv equals the repository's data\models.tsv byte for byte, and every row's SHA-256 matches data\*.sha256 (WIN-W9 §1.6).
Section 'data\models.tsv'
if ($files.ContainsKey('data\models.tsv')) {
    $repoModels = Join-Path $Repo 'data\models.tsv'
    $gotHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\models.tsv']).Hash.ToLowerInvariant()
    $wantHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $repoModels).Hash.ToLowerInvariant()
    Write-Host "$gotHash  data\models.tsv (repo $wantHash)"
    if ($gotHash -ne $wantHash) { Fail 'Files' 'data\models.tsv differs from repository data\models.tsv' }
    $rows = @([IO.File]::ReadAllLines($files['data\models.tsv']) | Where-Object { $_ -and -not $_.StartsWith('#') })
    if ($rows.Count -ne 5) { Fail 'Files' "data\models.tsv has $($rows.Count) rows, expected 5" }
    foreach ($row in $rows) {
        $cols = $row -split "`t"
        if ($cols.Count -ne 4) { Fail 'Files' "data\models.tsv malformed row: $row"; continue }
        $shaPath = Join-Path $Repo "data\$($cols[0]).sha256"
        if (-not (Test-Path -LiteralPath $shaPath -PathType Leaf)) { Fail 'Files' "data\models.tsv references unknown model $($cols[0])"; continue }
        $wantRow = ([IO.File]::ReadAllText($shaPath).Trim() -split '\s+')[0].ToLowerInvariant()
        if ($cols[1].ToLowerInvariant() -ne $wantRow) { Fail 'Files' "data\models.tsv hash for $($cols[0]) is $($cols[1]), data/$($cols[0]).sha256 says $wantRow" }
    }
}

# lexicon-core.sjlx (docs/spec/lexicon-binary.md §7) is optional for the core: rebuilt from the repository's data\lexicon by the same evaluation CLI
# (scripts/windows/build-msi.ps1 built it in the repository's target folder; cargo is a no-op when it is current), it must equal the installed one byte for byte.
Section 'lexicon-core.sjlx'
if ($files.ContainsKey('data\lexicon\lexicon-core.sjlx')) {
    & cargo build --release --locked --manifest-path (Join-Path $Repo 'Cargo.toml') -p cli --bin shanjie-eval
    if ($LASTEXITCODE -ne 0) { throw "cargo build of shanjie-eval exited with $LASTEXITCODE" }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Repo 'target' }
    $rebuilt = Join-Path $Work 'lexicon-core.sjlx'
    & (Join-Path $target 'release\shanjie-eval.exe') lexbin build --lexicon (Join-Path $Repo 'data\lexicon') --out $rebuilt
    if ($LASTEXITCODE -ne 0) { throw "shanjie-eval lexbin build exited with $LASTEXITCODE" }
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\lexicon\lexicon-core.sjlx']).Hash.ToLowerInvariant()
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $rebuilt).Hash.ToLowerInvariant()
    Write-Host "$got  data\lexicon\lexicon-core.sjlx (rebuilt $want)"
    if ($got -ne $want) { Fail 'Files' "data\lexicon\lexicon-core.sjlx differs from the one rebuilt from data\lexicon" }
}

# english-auto.sjea (docs/spec/english-mixed.md §1.2): rebuilt from data\lexicon\english.tsv by the same evaluation CLI; must match byte for byte.
Section 'english-auto.sjea'
if ($files.ContainsKey('data\lexicon\english-auto.sjea')) {
    & cargo build --release --locked --manifest-path (Join-Path $Repo 'Cargo.toml') -p cli --bin shanjie-eval
    if ($LASTEXITCODE -ne 0) { throw "cargo build of shanjie-eval exited with $LASTEXITCODE" }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Repo 'target' }
    $rebuiltEng = Join-Path $Work 'english-auto.sjea'
    & (Join-Path $target 'release\shanjie-eval.exe') engauto build --lexicon (Join-Path $Repo 'data\lexicon') --out $rebuiltEng
    if ($LASTEXITCODE -ne 0) { throw "shanjie-eval engauto build exited with $LASTEXITCODE" }
    $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\lexicon\english-auto.sjea']).Hash.ToLowerInvariant()
    $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $rebuiltEng).Hash.ToLowerInvariant()
    Write-Host "$got  data\lexicon\english-auto.sjea (rebuilt $want)"
    if ($got -ne $want) { Fail 'Files' "data\lexicon\english-auto.sjea differs from the one rebuilt from data\lexicon" }
}

# predidx-core.sjpi (docs/spec/prediction-index-binary.md §5) is optional for the core the same way: rebuilt by the same evaluation CLI from the lexicon rebuilt above
# (copied beside the repository's data\lexicon texts, which `predidx build` reads) and the repository's data\lm\bigram.sjlm with its two side files (kn.sjkn, classes.sjc), checked against their recorded hashes first.
Section 'predidx-core.sjpi'
if ($files.ContainsKey('data\lexicon\predidx-core.sjpi')) {
    $rebuiltLex = Join-Path $Work 'lexicon-core.sjlx'
    $bigram = Join-Path $Repo 'data\lm\bigram.sjlm'
    $badModels = @('bigram.sjlm', 'kn.sjkn', 'classes.sjc' | Where-Object {
        $modelPath = Join-Path $Repo "data\lm\$_"
        $modelWant = ([IO.File]::ReadAllText((Join-Path $Repo "data\$_.sha256")).Trim() -split '\s+')[0].ToLowerInvariant()
        -not (Test-Path -LiteralPath $modelPath -PathType Leaf) -or (Get-FileHash -Algorithm SHA256 -LiteralPath $modelPath).Hash.ToLowerInvariant() -ne $modelWant
    })
    if (-not (Test-Path -LiteralPath $rebuiltLex -PathType Leaf)) {
        Fail 'Files' 'cannot rebuild predidx-core.sjpi: the rebuilt lexicon-core.sjlx is missing'
    } elseif ($badModels.Count -gt 0) {
        Fail 'Files' "cannot rebuild predidx-core.sjpi: missing in data\lm or not matching data\<name>.sha256: $($badModels -join ', ')"
    } else {
        $predSrc = Join-Path $Work 'predidx-src'
        if (Test-Path -LiteralPath $predSrc) { Remove-Item -LiteralPath $predSrc -Recurse -Force }
        Copy-Item -LiteralPath (Join-Path $Repo 'data\lexicon') -Destination $predSrc -Recurse
        Copy-Item -LiteralPath $rebuiltLex -Destination $predSrc -Force
        $rebuiltPred = Join-Path $Work 'predidx-core.sjpi'
        & (Join-Path $target 'release\shanjie-eval.exe') predidx build --lexicon $predSrc --lm $bigram --out $rebuiltPred
        if ($LASTEXITCODE -ne 0) { throw "shanjie-eval predidx build exited with $LASTEXITCODE" }
        $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\lexicon\predidx-core.sjpi']).Hash.ToLowerInvariant()
        $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $rebuiltPred).Hash.ToLowerInvariant()
        Write-Host "$got  data\lexicon\predidx-core.sjpi (rebuilt $want)"
        if ($got -ne $want) { Fail 'Files' 'data\lexicon\predidx-core.sjpi differs from the one rebuilt from data\lexicon and data\lm\bigram.sjlm' }
    }
}

# packs-default.sjpk (docs/spec/pack-layer-binary.md §6): rebuilt from the two files rebuilt above and the repository's data\packs, it must equal the installed one.
# An engine that refuses it builds the same layer on the heap without a word, so the installed files are then laid out as they are installed and loaded by the
# same evaluation CLI, which fails unless the engine uses all of the file.
Section 'packs-default.sjpk'
if ($files.ContainsKey('data\lexicon\packs-default.sjpk')) {
    $predSrc = Join-Path $Work 'predidx-src'
    $rebuiltPred = Join-Path $Work 'predidx-core.sjpi'
    if (-not (Test-Path -LiteralPath $rebuiltPred -PathType Leaf)) {
        Fail 'Files' 'cannot rebuild packs-default.sjpk: the rebuilt predidx-core.sjpi is missing'
    } else {
        Copy-Item -LiteralPath $rebuiltPred -Destination $predSrc -Force
        $rebuiltPacks = Join-Path $Work 'packs-default.sjpk'
        & (Join-Path $target 'release\shanjie-eval.exe') packimg build --lexicon $predSrc --packs (Join-Path $Repo 'data\packs') --lm (Join-Path $Repo 'data\lm\bigram.sjlm') --out $rebuiltPacks
        if ($LASTEXITCODE -ne 0) { throw "shanjie-eval packimg build exited with $LASTEXITCODE" }
        # load-derived.sjld (docs/spec/load-derived-binary.md §5) from the same folder; compared below.
        & (Join-Path $target 'release\shanjie-eval.exe') loadderived build --lexicon $predSrc --packs (Join-Path $Repo 'data\packs') --out (Join-Path $Work 'load-derived.sjld')
        if ($LASTEXITCODE -ne 0) { throw "shanjie-eval loadderived build exited with $LASTEXITCODE" }
        Remove-Item -LiteralPath $predSrc -Recurse -Force
        $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\lexicon\packs-default.sjpk']).Hash.ToLowerInvariant()
        $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $rebuiltPacks).Hash.ToLowerInvariant()
        Write-Host "$got  data\lexicon\packs-default.sjpk (rebuilt $want)"
        if ($got -ne $want) { Fail 'Files' 'data\lexicon\packs-default.sjpk differs from the one rebuilt from data\lexicon, data\packs and data\lm\bigram.sjlm' }
    }
    $installed = Join-Path $Work 'installed'
    if (Test-Path -LiteralPath $installed) { Remove-Item -LiteralPath $installed -Recurse -Force }
    foreach ($name in $files.Keys) {
        if ($name -notmatch '^data\\(lexicon|packs|lm)\\') { continue }
        $to = Join-Path $installed $name
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $to) | Out-Null
        Copy-Item -LiteralPath $files[$name] -Destination $to
    }
    & (Join-Path $target 'release\shanjie-eval.exe') packimg check --lexicon (Join-Path $installed 'data\lexicon') --packs (Join-Path $installed 'data\packs') --lm (Join-Path $installed 'data\lm\bigram.sjlm')
    if ($LASTEXITCODE -ne 0) { Fail 'Files' 'an engine does not use the installed data\lexicon\packs-default.sjpk' }
    # load-derived.sjld must equal the rebuilt one, an engine must use it, and what it says is worked out again from the installed texts.
    Section 'load-derived.sjld'
    $rebuiltDerived = Join-Path $Work 'load-derived.sjld'
    if (-not (Test-Path -LiteralPath $rebuiltDerived -PathType Leaf)) {
        Fail 'Files' 'load-derived.sjld was not rebuilt'
    } elseif ($files.ContainsKey('data\lexicon\load-derived.sjld')) {
        $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $files['data\lexicon\load-derived.sjld']).Hash.ToLowerInvariant()
        $want = (Get-FileHash -Algorithm SHA256 -LiteralPath $rebuiltDerived).Hash.ToLowerInvariant()
        Write-Host "$got  data\lexicon\load-derived.sjld (rebuilt $want)"
        if ($got -ne $want) { Fail 'Files' 'data\lexicon\load-derived.sjld differs from the one rebuilt from data\lexicon and data\packs' }
        & (Join-Path $target 'release\shanjie-eval.exe') loadderived check --exact --lexicon (Join-Path $installed 'data\lexicon') --packs (Join-Path $installed 'data\packs') --lm (Join-Path $installed 'data\lm\bigram.sjlm')
        if ($LASTEXITCODE -ne 0) { Fail 'Files' 'an engine does not use the installed data\lexicon\load-derived.sjld, or it is not what the installed texts give' }
    }
    Remove-Item -LiteralPath $installed -Recurse -Force
}

# The attribution file's first paragraph names exactly these files (the template scripts/cc-by-sa-4.0-attribution.txt.in, which
# scripts/windows/build-msi.ps1 expands for the MSI and scripts/attribution.sh for the macOS app and the Linux data package).
$attributed = @('bopomola-data.txt', 'sandhi-add.tsv', 'overlay-add.tsv', 'names-add.tsv', 'lexicon-core.sjlx', 'predidx-core.sjpi', 'packs-default.sjpk', 'load-derived.sjld', 'packs/acg-add.tsv', 'packs/acg-sources.tsv', 'packs/acg.json', 'packs/it-add.tsv', 'packs/it-sources.tsv', 'packs/it.json',
    'packs/meme-add.tsv', 'packs/meme-sources.tsv', 'packs/meme.json',
    'demote.tsv', 'std-exempt.tsv', 'digits.tsv', 'english.tsv', 'english-auto.sjea', 'bigram.sjlm', 'classes.sjc', 'kn.sjkn', 'trigram.sjt3', 'tinylm.sjtl')
Section 'CC-BY-SA-4.0-attribution.txt'
if ($files.ContainsKey('LICENSES\CC-BY-SA-4.0-attribution.txt')) {
    $text = [IO.File]::ReadAllText($files['LICENSES\CC-BY-SA-4.0-attribution.txt']) -replace "`r`n", "`n"
    $i = $text.IndexOf('are licensed')
    if ($i -lt 0) { Fail 'Attribution' 'no "are licensed" in the attribution file' }
    else {
        $named = @(($text.Substring(0, $i) -replace '\s+', ' ') -split ',| and ' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        Write-Host ($named -join ' | ')
        foreach ($n in $attributed) { if ($named -cnotcontains $n) { Fail 'Attribution' "the first paragraph does not name $n" } }
        foreach ($n in $named) { if ($attributed -cnotcontains $n) { Fail 'Attribution' "the first paragraph names $n, which is not in the list" } }
        if ($named.Count -ne $attributed.Count) { Fail 'Attribution' "the first paragraph names $($named.Count) files, the list has $($attributed.Count)" }
    }
    $memeMatch = [regex]::Match($text, '(?m)^packs/meme-add\.tsv:.*\n(?:  .*\n?)*')
    if (-not $memeMatch.Success) {
        Fail 'Attribution' 'missing packs/meme-add.tsv: attribution paragraph'
    } else {
        $para = $memeMatch.Value
        foreach ($req in 'Fandom 迷因 Wiki', 'PTT 鄉民百科', 'Wikipedia') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "packs/meme-add.tsv paragraph missing attribution for '$req'"
            }
        }
    }
    $medicalMatch = [regex]::Match($text, '(?m)^packs/medical-add\.tsv, packs/medical-boost\.tsv, packs/medical-sources\.tsv and packs/medical\.json:.*\n(?:  .*\n?)*')
    if (-not $medicalMatch.Success) {
        Fail 'Attribution' 'missing packs/medical-add.tsv attribution paragraph'
    } else {
        $para = $medicalMatch.Value
        foreach ($req in '國家教育研究院', '衛生福利部食品藥物管理署', 'Wikipedia') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "packs/medical-add.tsv paragraph missing attribution for '$req'"
            }
        }
    }
    $legalMatch = [regex]::Match($text, '(?m)^packs/legal-add\.tsv, packs/legal-boost\.tsv, packs/legal-sources\.tsv and packs/legal\.json:.*\n(?:  .*\n?)*')
    if (-not $legalMatch.Success) {
        Fail 'Attribution' 'missing packs/legal-add.tsv attribution paragraph'
    } else {
        $para = $legalMatch.Value
        foreach ($req in '法務部', 'Wikipedia') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "packs/legal-add.tsv paragraph missing attribution for '$req'"
            }
        }
    }
    $astroMatch = [regex]::Match($text, '(?m)^packs/astro-add\.tsv, packs/astro-boost\.tsv, packs/astro-sources\.tsv and packs/astro\.json:.*\n(?:  .*\n?)*')
    if (-not $astroMatch.Success) {
        Fail 'Attribution' 'missing packs/astro-add.tsv attribution paragraph'
    } else {
        $para = $astroMatch.Value
        foreach ($req in 'Wikipedia') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "packs/astro-add.tsv paragraph missing attribution for '$req'"
            }
        }
    }
    $acgmemeParas = [regex]::Matches($text, '(?m)^packs/acgmeme-add\.tsv and packs/acgmeme\.json:.*\n(?:  .*\n?)*')
    if ($acgmemeParas.Count -ne 1) {
        Fail 'Attribution' "expected exactly one packs/acgmeme-add.tsv attribution paragraph, found $($acgmemeParas.Count)"
    } else {
        $para = $acgmemeParas[0].Value
        foreach ($req in 'packs/acgmeme-add.tsv', 'packs/acgmeme.json', 'miyago9267/mygo-searcher', '@miyago9267') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "packs/acgmeme-add.tsv paragraph missing '$req'"
            }
        }
    }
    $chewingParas = [regex]::Matches($text, '(?m)^chewing-symbols\.dat:.*\n(?:  .*\n?)*')
    if ($chewingParas.Count -ne 1) {
        Fail 'Attribution' "expected exactly one chewing-symbols.dat attribution paragraph, found $($chewingParas.Count)"
    } else {
        $para = $chewingParas[0].Value
        foreach ($req in 'chewing-symbols.dat', 'libchewing-data', 'CC BY 4.0', 'libchewing-data-CC-BY-4.0.txt') {
            if ($para -notmatch [regex]::Escape($req)) {
                Fail 'Attribution' "chewing-symbols.dat paragraph missing '$req'"
            }
        }
    }
    if ($text -match 'Sparkle') { Fail 'Attribution' 'attribution text must not name Sparkle (not shipped on Windows)' }
}

# ---- the binaries ----
$productNode = @(Nodes '/w:Wix/w:Product')
$msiProductName = if ($productNode.Count -eq 1) { Attr $productNode[0] 'Name' } else { '' }
$msiVersion = if ($productNode.Count -eq 1) { Attr $productNode[0] 'Version' } else { '' }
Write-Host "MSI Product: Name='$msiProductName' Version='$msiVersion'"
if ($msiProductName -cne '善解輸入法') { Fail 'Product' "MSI Product/@Name is '$msiProductName', expected '善解輸入法'" }

$forbiddenNetDlls = @(
    'winhttp.dll', 'wininet.dll', 'ws2_32.dll', 'wsock32.dll', 'dnsapi.dll', 'urlmon.dll',
    'iphlpapi.dll', 'mswsock.dll', 'cryptnet.dll', 'httpapi.dll', 'webservices.dll',
    'secur32.dll', 'schannel.dll', 'wintrust.dll'
)
function Check-NetworkDlls([string]$Area, [string]$Label, [string[]]$Deps, [string[]]$Imports, [bool]$AllowWinHttp) {
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in @($Deps) + @($Imports)) {
        if ($line -match '(?i)^\s+(\S+\.dll)$') {
            $null = $seen.Add($Matches[1].Trim().ToLowerInvariant())
        }
    }
    foreach ($dll in $seen) {
        # S8-SEC-03: keep wintrust.dll globally in $forbiddenNetDlls; exempt ONLY ('winhttp.dll', 'wintrust.dll') on shanjie-settings.exe.
        if ($AllowWinHttp -and ($dll -eq 'winhttp.dll' -or $dll -eq 'wintrust.dll')) { continue }
        if ($forbiddenNetDlls -contains $dll -or $dll -match '^api-ms-win-.*winhttp' -or $dll -match '^api-ms-win-net-') {
            Fail $Area "$Label imports forbidden network DLL $dll"
        }
    }
}
function Check-PeVersionInfo([string]$Area, [string]$Label, [string]$Path, [string]$WantName, [string]$WantVersion, [string]$WantOriginalFilename = '') {
    $vi = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path)
    $numFile = "$($vi.FileMajorPart).$($vi.FileMinorPart).$($vi.FileBuildPart)"
    $numProd = "$($vi.ProductMajorPart).$($vi.ProductMinorPart).$($vi.ProductBuildPart)"
    Write-Host "  $Label VERSIONINFO: ProductName='$($vi.ProductName)' ProductVersion='$($vi.ProductVersion)' FileVersion='$($vi.FileVersion)' NumFile=$numFile NumProd=$numProd OriginalFilename='$($vi.OriginalFilename)' InternalName='$($vi.InternalName)'"
    if ($vi.ProductName -cne $WantName) { Fail $Area "$Label ProductName is '$($vi.ProductName)', expected '$WantName'" }
    if ($vi.ProductVersion -cne $WantVersion) { Fail $Area "$Label ProductVersion is '$($vi.ProductVersion)', expected '$WantVersion'" }
    if ($vi.FileVersion -cne $WantVersion) { Fail $Area "$Label FileVersion is '$($vi.FileVersion)', expected '$WantVersion'" }
    if ($numFile -cne $WantVersion) { Fail $Area "$Label numeric FileVersion is '$numFile', expected '$WantVersion'" }
    if ($numProd -cne $WantVersion) { Fail $Area "$Label numeric ProductVersion is '$numProd', expected '$WantVersion'" }
    if ($WantOriginalFilename) {
        if ($vi.OriginalFilename -cne $WantOriginalFilename) { Fail $Area "$Label OriginalFilename is '$($vi.OriginalFilename)', expected '$WantOriginalFilename'" }
        if ($vi.InternalName -cne $WantOriginalFilename) { Fail $Area "$Label InternalName is '$($vi.InternalName)', expected '$WantOriginalFilename'" }
    }
}

$expectedMachine = if ($Arch -eq 'arm64') { 'AA64' } else { '8664' }
function Check-PeMachine([string]$Label, [string[]]$Headers, [string]$WantMachine = $expectedMachine) {
    $m = @($Headers | Where-Object { $_ -match '^\s*([0-9A-Fa-f]+)\s+machine\b' })
    if ($m.Count -ne 1) {
        Fail 'Arch' "$Label`: could not read PE machine header"
        return $false
    }
    $null = $m[0] -match '^\s*([0-9A-Fa-f]+)\s+machine\b'
    $machine = $Matches[1].ToUpperInvariant()
    Write-Host "  $Label`: machine=$machine (expected $WantMachine)"
    if ($machine -cne $WantMachine) {
        Fail 'Arch' "$Label`: PE machine is '$machine', expected '$WantMachine'"
        return $false
    }
    return $true
}

if ($Arch -eq 'arm64' -and -not ('ShanjieArm64xInspector' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Text;

public sealed class Arm64xReport {
    public List<string> ArchErrors = new List<string>();
    public List<string> BinaryErrors = new List<string>();
    public uint ChpeVersion;
    public int Arm64RangeCount;
    public int Arm64EcRangeCount;
    public int X64RangeCount;
    public int DvrtFixupsApplied;
    public ushort PostMachine;
    public uint NativeEntryPoint;
    public int NativeEntryKind = -1;
    public uint PostEntryPoint;
    public int PostEntryKind = -1;
    public ushort PostDllCharacteristics;
    public uint PostExceptionRva;
    public uint PostExceptionSize;
    public uint PostDelayImportRva;
    public uint PostDelayImportSize;
    public int CodeViewDebugEntries;
    public int NativeTlsCallbackCount;
    public int PostTlsCallbackCount;
    public int NativeNumberOfFunctions;
    public int NativeNumberOfNames;
    public int NativeForwarderCount;
    public List<string> NativeExports = new List<string>();
    public int EcNumberOfFunctions;
    public int EcNumberOfNames;
    public int EcForwarderCount;
    public List<string> EcExports = new List<string>();
    public List<string> PostImportedDlls = new List<string>();
    public List<string> PostImportedSymbols = new List<string>();
}

public static class ShanjieArm64xInspector {
    private const uint MaxImageSize = 64u * 1024u * 1024u;
    private const ushort MachineArm64 = 0xAA64;
    private const ushort MachineAmd64 = 0x8664;
    private const ushort Pe32PlusMagic = 0x020B;
    private const ushort DllCharHighEntropyVa = 0x0020;
    private const ushort DllCharDynamicBase = 0x0040;
    private const ushort DllCharNxCompat = 0x0100;

    private struct SectionInfo {
        public uint VirtualAddress;
        public uint VirtualSize;
        public uint RawAddress;
        public uint RawSize;
    }

    private struct CodeRange {
        public uint Start;
        public uint End;
        public int Kind; // 0=arm64, 1=arm64ec, 2=x64
    }

    private static ushort ReadU16(byte[] buf, int off) {
        if (off < 0 || off + 2 > buf.Length) throw new InvalidDataException("out-of-bounds u16 read at 0x" + off.ToString("X"));
        return (ushort)(buf[off] | (buf[off + 1] << 8));
    }

    private static uint ReadU32(byte[] buf, int off) {
        if (off < 0 || off + 4 > buf.Length) throw new InvalidDataException("out-of-bounds u32 read at 0x" + off.ToString("X"));
        return (uint)(buf[off] | (buf[off + 1] << 8) | (buf[off + 2] << 16) | (buf[off + 3] << 24));
    }

    private static ulong ReadU64(byte[] buf, int off) {
        ulong lo = ReadU32(buf, off);
        ulong hi = ReadU32(buf, off + 4);
        return lo | (hi << 32);
    }

    private static void WriteU32(byte[] buf, int off, uint val) {
        if (off < 0 || off + 4 > buf.Length) throw new InvalidDataException("out-of-bounds u32 write at 0x" + off.ToString("X"));
        buf[off] = (byte)(val & 0xFF);
        buf[off + 1] = (byte)((val >> 8) & 0xFF);
        buf[off + 2] = (byte)((val >> 16) & 0xFF);
        buf[off + 3] = (byte)((val >> 24) & 0xFF);
    }

    private static string ReadCString(byte[] buf, int rva, int maxLen) {
        if (rva < 0 || rva >= buf.Length) throw new InvalidDataException("out-of-bounds string RVA 0x" + rva.ToString("X"));
        int end = rva;
        int limit = Math.Min(buf.Length, rva + maxLen);
        while (end < limit && buf[end] != 0) end++;
        if (end >= buf.Length || buf[end] != 0) throw new InvalidDataException("unterminated string at RVA 0x" + rva.ToString("X"));
        return Encoding.ASCII.GetString(buf, rva, end - rva);
    }

    private static int ClassifyCodeRva(List<CodeRange> ranges, uint rva) {
        for (int i = 0; i < ranges.Count; i++) {
            if (rva >= ranges[i].Start && rva < ranges[i].End) return ranges[i].Kind;
        }
        return -1;
    }

    private static string KindName(int kind) {
        switch (kind) {
            case 0: return "arm64";
            case 1: return "arm64ec";
            case 2: return "x64";
            default: return "unmapped";
        }
    }

    private static void ParseExports(
        byte[] img, int optOff, int dirCount, List<CodeRange> ranges, bool isEcView,
        out int numFuncs, out int numNames, out int forwarders, List<string> names, List<string> errors
    ) {
        numFuncs = 0; numNames = 0; forwarders = 0;
        if (dirCount < 1) { errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " view missing EXPORT directory slot"); return; }
        uint expRva = ReadU32(img, optOff + 112);
        uint expSize = ReadU32(img, optOff + 116);
        if (expRva == 0 || expSize < 40) {
            errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " view has empty EXPORT directory");
            return;
        }
        int eOff = checked((int)expRva);
        uint nf = ReadU32(img, eOff + 20);
        uint nn = ReadU32(img, eOff + 24);
        uint aof = ReadU32(img, eOff + 28);
        uint aon = ReadU32(img, eOff + 32);
        uint aono = ReadU32(img, eOff + 36);
        if (nf > 4096 || nn > 4096) {
            errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " view export count exceeds bound");
            return;
        }
        numFuncs = (int)nf;
        numNames = (int)nn;
        string viewLabel = isEcView ? "post-DVRT EC" : "native ARM64";
        var namedOrdinals = new HashSet<int>();
        for (int i = 0; i < (int)nn; i++) {
            uint nameRva = ReadU32(img, checked((int)aon + i * 4));
            string sym = ReadCString(img, checked((int)nameRva), 256);
            names.Add(sym);
            ushort ordIdx = ReadU16(img, checked((int)aono + i * 2));
            if (ordIdx >= nf) {
                errors.Add(viewLabel + " export '" + sym + "' ordinal index out of range");
                continue;
            }
            namedOrdinals.Add((int)ordIdx);
            uint funcRva = ReadU32(img, checked((int)aof + ordIdx * 4));
            if (funcRva >= expRva && funcRva < checked(expRva + expSize)) {
                forwarders++;
                errors.Add(viewLabel + " export '" + sym + "' is a forwarder (forbidden in single-file ARM64X)");
                continue;
            }
            int k = ClassifyCodeRva(ranges, funcRva);
            if (isEcView) {
                if (k != 1 && k != 2) {
                    errors.Add(viewLabel + " export '" + sym + "' RVA 0x" + funcRva.ToString("X") + " maps to " + KindName(k) + ", expected arm64ec/x64");
                }
            } else {
                if (k != 0) {
                    errors.Add(viewLabel + " export '" + sym + "' RVA 0x" + funcRva.ToString("X") + " maps to " + KindName(k) + ", expected arm64");
                }
            }
        }
        for (int i = 0; i < (int)nf; i++) {
            uint funcRva = ReadU32(img, checked((int)aof + i * 4));
            if (funcRva != 0 && !namedOrdinals.Contains(i)) {
                errors.Add(viewLabel + " export ordinal index " + i + " (RVA 0x" + funcRva.ToString("X") + ") is unnamed (ordinal-only export forbidden)");
            }
        }
    }

    private static int CheckTlsCallbacks(
        byte[] img, int optOff, int dirCount, ulong imageBase, uint sizeOfImage,
        List<CodeRange> ranges, bool isEcView, List<string> errors
    ) {
        if (dirCount <= 9) return 0;
        uint tlsRva = ReadU32(img, optOff + 112 + 9 * 8);
        uint tlsSize = ReadU32(img, optOff + 116 + 9 * 8);
        if (tlsRva == 0 || tlsSize == 0) return 0;
        if (tlsSize < 40) {
            errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " TLS directory truncated");
            return 0;
        }
        ulong cbTableVa = ReadU64(img, checked((int)tlsRva + 24));
        if (cbTableVa == 0) return 0;
        if (cbTableVa < imageBase) {
            errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " TLS AddressOfCallBacks VA below ImageBase");
            return 0;
        }
        int cbTableRva = checked((int)(cbTableVa - imageBase));
        int count = 0;
        for (int i = 0; i < 65; i++) {
            ulong cbVa = ReadU64(img, checked(cbTableRva + i * 8));
            if (cbVa == 0) break;
            if (i == 64) {
                errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " TLS callback list exceeds 64 entries");
                break;
            }
            count++;
            if (cbVa < imageBase) {
                errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " TLS callback VA below ImageBase");
                continue;
            }
            ulong rel = cbVa - imageBase;
            if (rel >= sizeOfImage) {
                errors.Add((isEcView ? "post-DVRT EC" : "native ARM64") + " TLS callback RVA out of image bounds");
                continue;
            }
            uint cbRva = (uint)rel;
            int k = ClassifyCodeRva(ranges, cbRva);
            if (isEcView) {
                if (k != 1 && k != 2) {
                    errors.Add("post-DVRT EC TLS callback RVA 0x" + cbRva.ToString("X") + " maps to " + KindName(k) + " (0xc0000096 risk; rust-lang/rust#145154)");
                }
            } else {
                if (k != 0) {
                    errors.Add("native ARM64 TLS callback RVA 0x" + cbRva.ToString("X") + " maps to " + KindName(k) + ", expected arm64");
                }
            }
        }
        return count;
    }

    public static Arm64xReport Inspect(string path) {
        var r = new Arm64xReport();
        try {
            byte[] raw = File.ReadAllBytes(path);
            if (raw.Length < 0x40 || ReadU16(raw, 0) != 0x5A4D) {
                r.ArchErrors.Add("missing MZ DOS header");
                return r;
            }
            int lfanew = checked((int)ReadU32(raw, 0x3C));
            if (lfanew < 0x40 || ReadU32(raw, lfanew) != 0x00004550u) {
                r.ArchErrors.Add("missing PE signature");
                return r;
            }
            int peOff = checked(lfanew + 4);
            ushort machine = ReadU16(raw, peOff);
            ushort numSections = ReadU16(raw, peOff + 2);
            ushort sizeOfOpt = ReadU16(raw, peOff + 16);
            if (machine != MachineArm64) {
                r.ArchErrors.Add("COFF Machine is 0x" + machine.ToString("X4") + ", expected 0xAA64");
                return r;
            }
            if (numSections == 0 || numSections > 96) {
                r.ArchErrors.Add("invalid PE section count " + numSections);
                return r;
            }
            int optOff = checked(peOff + 20);
            if (sizeOfOpt < 112 || ReadU16(raw, optOff) != Pe32PlusMagic) {
                r.ArchErrors.Add("not a PE32+ image");
                return r;
            }
            uint nativeEntry = ReadU32(raw, optOff + 16);
            ulong imageBase = ReadU64(raw, optOff + 24);
            uint sizeOfImage = ReadU32(raw, optOff + 56);
            uint sizeOfHeaders = ReadU32(raw, optOff + 60);
            uint numDirs = ReadU32(raw, optOff + 108);
            if (sizeOfImage == 0 || sizeOfImage > MaxImageSize || sizeOfHeaders == 0 || sizeOfHeaders > sizeOfImage || sizeOfHeaders > (uint)raw.Length) {
                r.ArchErrors.Add("invalid SizeOfImage/SizeOfHeaders (SizeOfImage=" + sizeOfImage + ")");
                return r;
            }
            if (numDirs < 14 || numDirs > 32 || sizeOfOpt < 112 + numDirs * 8) {
                r.ArchErrors.Add("invalid PE DataDirectory count " + numDirs);
                return r;
            }
            int secOff = checked(optOff + sizeOfOpt);
            var sections = new SectionInfo[numSections];
            byte[] nativeImg = new byte[sizeOfImage];
            Buffer.BlockCopy(raw, 0, nativeImg, 0, checked((int)sizeOfHeaders));
            for (int i = 0; i < numSections; i++) {
                int s = checked(secOff + i * 40);
                var si = new SectionInfo {
                    VirtualSize = ReadU32(raw, s + 8),
                    VirtualAddress = ReadU32(raw, s + 12),
                    RawSize = ReadU32(raw, s + 16),
                    RawAddress = ReadU32(raw, s + 20),
                };
                sections[i] = si;
                if (si.RawSize > 0) {
                    if ((ulong)si.RawAddress + si.RawSize > (ulong)raw.Length) {
                        r.ArchErrors.Add("section " + i + " raw range exceeds file size");
                        return r;
                    }
                    uint copyLen = si.VirtualSize > 0 ? Math.Min(si.RawSize, si.VirtualSize) : si.RawSize;
                    if ((ulong)si.VirtualAddress + copyLen > (ulong)sizeOfImage) {
                        r.ArchErrors.Add("section " + i + " virtual range exceeds SizeOfImage");
                        return r;
                    }
                    Buffer.BlockCopy(raw, checked((int)si.RawAddress), nativeImg, checked((int)si.VirtualAddress), checked((int)copyLen));
                }
            }

            // Load Config Directory (index 10): link.exe sets DataDirectory[10].Size to historical 0x40;
            // the authoritative structure length is the first uint32 field (Size) inside the directory itself.
            uint lcRvaU = ReadU32(nativeImg, optOff + 112 + 10 * 8);
            uint lcSizeU = ReadU32(nativeImg, optOff + 116 + 10 * 8);
            if (lcRvaU == 0 || lcSizeU < 4) {
                r.ArchErrors.Add("missing LOAD_CONFIG directory (cannot hold CHPE/DVRT fields)");
                return r;
            }
            int lcRva = checked((int)lcRvaU);
            uint lcStructSize = ReadU32(nativeImg, lcRva);
            if (lcStructSize < 0xE8 || (ulong)lcRvaU + lcStructSize > (ulong)sizeOfImage) {
                r.ArchErrors.Add("LOAD_CONFIG Size 0x" + lcStructSize.ToString("X") + " < 0xE8 or out of bounds (no ARM64X CHPE/DVRT metadata)");
                return r;
            }

            // CHPE / ARM64EC Metadata
            ulong chpeVa = ReadU64(nativeImg, lcRva + 0xC8);
            if (chpeVa == 0 || chpeVa < imageBase || (chpeVa - imageBase) >= sizeOfImage) {
                r.ArchErrors.Add("missing or out-of-bounds CHPEMetadataPointer (not ARM64X)");
                return r;
            }
            int chpeRva = checked((int)(chpeVa - imageBase));
            r.ChpeVersion = ReadU32(nativeImg, chpeRva);
            uint codeMapRva = ReadU32(nativeImg, chpeRva + 4);
            uint codeMapCount = ReadU32(nativeImg, chpeRva + 8);
            if (r.ChpeVersion < 2) {
                r.ArchErrors.Add("CHPE Version is " + r.ChpeVersion + ", expected >= 2");
                return r;
            }
            if (codeMapRva == 0 || codeMapCount == 0 || codeMapCount > 4096) {
                r.ArchErrors.Add("missing or unbounded CHPE CodeMap (count=" + codeMapCount + ")");
                return r;
            }
            var ranges = new List<CodeRange>((int)codeMapCount);
            for (int i = 0; i < (int)codeMapCount; i++) {
                int entryOff = checked((int)codeMapRva + i * 8);
                uint addrBits = ReadU32(nativeImg, entryOff);
                uint len = ReadU32(nativeImg, entryOff + 4);
                uint start = addrBits & ~3u;
                int kind = (int)(addrBits & 3u);
                if (len == 0 || (ulong)start + len > (ulong)sizeOfImage) {
                    r.ArchErrors.Add("CHPE CodeMap entry " + i + " out of image bounds");
                    return r;
                }
                ranges.Add(new CodeRange { Start = start, End = start + len, Kind = kind });
                if (kind == 0) r.Arm64RangeCount++;
                else if (kind == 1) r.Arm64EcRangeCount++;
                else if (kind == 2) r.X64RangeCount++;
            }
            if (r.Arm64RangeCount == 0 || r.Arm64EcRangeCount == 0) {
                r.ArchErrors.Add("CHPE CodeMap must contain both arm64 (" + r.Arm64RangeCount + ") and arm64ec (" + r.Arm64EcRangeCount + ") ranges");
                return r;
            }

            // Locate DVRT via DynamicValueRelocTableSection (1-based) + Offset, fallback VA
            uint dvrtSecOff = ReadU32(nativeImg, lcRva + 0xE0);
            ushort dvrtSecIdx = ReadU16(nativeImg, lcRva + 0xE4);
            int dvrtRva;
            if (dvrtSecIdx > 0) {
                if (dvrtSecIdx > numSections) {
                    r.ArchErrors.Add("DynamicValueRelocTableSection " + dvrtSecIdx + " exceeds section count " + numSections);
                    return r;
                }
                ulong secStart = sections[dvrtSecIdx - 1].VirtualAddress;
                ulong loc = checked(secStart + dvrtSecOff);
                if (loc >= sizeOfImage) {
                    r.ArchErrors.Add("DynamicValueRelocTable section+offset exceeds SizeOfImage");
                    return r;
                }
                dvrtRva = checked((int)loc);
            } else {
                ulong dvrtVa = ReadU64(nativeImg, lcRva + 0xC0);
                if (dvrtVa == 0 || dvrtVa < imageBase || (dvrtVa - imageBase) >= sizeOfImage) {
                    r.ArchErrors.Add("missing DynamicValueRelocTable (not ARM64X)");
                    return r;
                }
                dvrtRva = checked((int)(dvrtVa - imageBase));
            }

            uint dvrtVersion = ReadU32(nativeImg, dvrtRva);
            uint dvrtSize = ReadU32(nativeImg, dvrtRva + 4);
            if ((dvrtVersion != 1 && dvrtVersion != 2) || dvrtSize == 0 || (ulong)dvrtRva + 8UL + dvrtSize > (ulong)sizeOfImage) {
                r.ArchErrors.Add("invalid DVRT header (Version=" + dvrtVersion + ", Size=" + dvrtSize + ")");
                return r;
            }

            byte[] ecImg = new byte[sizeOfImage];
            Buffer.BlockCopy(nativeImg, 0, ecImg, 0, checked((int)sizeOfImage));

            int dvrtPos = checked(dvrtRva + 8);
            int dvrtEnd = checked(dvrtPos + (int)dvrtSize);
            bool foundArm64x = false;
            int fixups = 0;

            while (dvrtPos < dvrtEnd) {
                ulong symbol;
                uint relocSize;
                int payloadStart;
                if (dvrtVersion == 1) {
                    if (dvrtPos + 12 > dvrtEnd) { r.ArchErrors.Add("truncated DVRT v1 entry"); return r; }
                    symbol = ReadU64(nativeImg, dvrtPos);
                    relocSize = ReadU32(nativeImg, dvrtPos + 8);
                    payloadStart = checked(dvrtPos + 12);
                } else {
                    if (dvrtPos + 24 > dvrtEnd) { r.ArchErrors.Add("truncated DVRT v2 entry"); return r; }
                    uint hdrSize = ReadU32(nativeImg, dvrtPos);
                    relocSize = ReadU32(nativeImg, dvrtPos + 4);
                    symbol = ReadU64(nativeImg, dvrtPos + 8);
                    if (hdrSize < 24 || dvrtPos + hdrSize > dvrtEnd) { r.ArchErrors.Add("invalid DVRT v2 HeaderSize " + hdrSize); return r; }
                    payloadStart = checked(dvrtPos + (int)hdrSize);
                }
                if ((ulong)payloadStart + relocSize > (ulong)dvrtEnd) {
                    r.ArchErrors.Add("DVRT symbol " + symbol + " payload exceeds DVRT Size");
                    return r;
                }
                int nextPos = checked(payloadStart + (int)relocSize);

                if (symbol == 6UL) { // IMAGE_DYNAMIC_RELOCATION_ARM64X
                    foundArm64x = true;
                    int bPos = payloadStart;
                    while (bPos < nextPos) {
                        if (bPos + 8 > nextPos) { r.ArchErrors.Add("truncated ARM64X base relocation block"); return r; }
                        uint pageRva = ReadU32(nativeImg, bPos);
                        uint blockSize = ReadU32(nativeImg, bPos + 4);
                        if (blockSize < 8 || (blockSize & 3u) != 0 || (ulong)bPos + blockSize > (ulong)nextPos) {
                            r.ArchErrors.Add("invalid ARM64X base relocation block size " + blockSize);
                            return r;
                        }
                        int p = checked(bPos + 8);
                        int bEnd = checked(bPos + (int)blockSize);
                        while (p + 2 <= bEnd) {
                            ushort meta = ReadU16(nativeImg, p);
                            p += 2;
                            if (meta == 0) continue; // padding
                            int off = meta & 0x0FFF;
                            int typ = (meta >> 12) & 0x3;
                            int szField = (meta >> 14) & 0x3;
                            int targetRva = checked((int)pageRva + off);
                            if (typ == 0) { // ZEROFILL
                                if (szField < 1 || szField > 3) { r.ArchErrors.Add("invalid ARM64X ZEROFILL size field " + szField); return r; }
                                int byteLen = 1 << szField;
                                if ((ulong)targetRva + (ulong)byteLen > (ulong)sizeOfImage) { r.ArchErrors.Add("ARM64X ZEROFILL out of image bounds"); return r; }
                                Array.Clear(ecImg, targetRva, byteLen);
                                fixups++;
                            } else if (typ == 1) { // VALUE
                                if (szField < 1 || szField > 3) { r.ArchErrors.Add("invalid ARM64X VALUE size field " + szField); return r; }
                                int byteLen = 1 << szField;
                                if (p + byteLen > bEnd || (ulong)targetRva + (ulong)byteLen > (ulong)sizeOfImage) { r.ArchErrors.Add("ARM64X VALUE out of bounds"); return r; }
                                Buffer.BlockCopy(nativeImg, p, ecImg, targetRva, byteLen);
                                p += byteLen;
                                fixups++;
                            } else if (typ == 2) { // DELTA
                                int sign = (meta >> 14) & 1;
                                int scale = (meta >> 15) & 1;
                                if (p + 2 > bEnd || (ulong)targetRva + 4UL > (ulong)sizeOfImage) { r.ArchErrors.Add("ARM64X DELTA out of bounds"); return r; }
                                ushort rawDelta = ReadU16(nativeImg, p);
                                p += 2;
                                long delta = (long)rawDelta * (scale == 1 ? 8L : 4L);
                                if (sign == 1) delta = -delta;
                                uint cur = ReadU32(ecImg, targetRva);
                                long updated = (long)cur + delta;
                                if (updated < 0 || updated > uint.MaxValue) { r.ArchErrors.Add("ARM64X DELTA overflow at RVA 0x" + targetRva.ToString("X")); return r; }
                                WriteU32(ecImg, targetRva, (uint)updated);
                                fixups++;
                            } else {
                                r.ArchErrors.Add("unknown ARM64X DVRT fixup type " + typ);
                                return r;
                            }
                        }
                        bPos = bEnd;
                    }
                }
                dvrtPos = nextPos;
            }

            if (!foundArm64x || fixups == 0) {
                r.ArchErrors.Add("DVRT contains no IMAGE_DYNAMIC_RELOCATION_ARM64X (symbol 6) fixups");
                return r;
            }
            r.DvrtFixupsApplied = fixups;

            // ---- Post-DVRT (x64 / ARM64EC) & Native dual-view semantic checks (FAIL [Binaries]) ----
            r.PostMachine = ReadU16(ecImg, peOff);
            if (r.PostMachine != MachineAmd64) {
                r.BinaryErrors.Add("post-DVRT PE Machine is 0x" + r.PostMachine.ToString("X4") + ", expected 0x8664 (AMD64/ARM64EC)");
            }

            r.NativeEntryPoint = nativeEntry;
            r.NativeEntryKind = ClassifyCodeRva(ranges, nativeEntry);
            if (nativeEntry == 0 || r.NativeEntryKind != 0) {
                r.BinaryErrors.Add("native ARM64 AddressOfEntryPoint 0x" + nativeEntry.ToString("X") + " maps to " + KindName(r.NativeEntryKind) + ", expected arm64");
            }

            r.PostEntryPoint = ReadU32(ecImg, optOff + 16);
            r.PostEntryKind = ClassifyCodeRva(ranges, r.PostEntryPoint);
            if (r.PostEntryPoint == 0 || (r.PostEntryKind != 1 && r.PostEntryKind != 2)) {
                r.BinaryErrors.Add("post-DVRT EC AddressOfEntryPoint 0x" + r.PostEntryPoint.ToString("X") + " maps to " + KindName(r.PostEntryKind) + ", expected arm64ec/x64");
            }

            r.PostDllCharacteristics = ReadU16(ecImg, optOff + 70);
            if ((r.PostDllCharacteristics & DllCharDynamicBase) == 0) r.BinaryErrors.Add("post-DVRT EC view lacks /DYNAMICBASE (ASLR)");
            if ((r.PostDllCharacteristics & DllCharNxCompat) == 0) r.BinaryErrors.Add("post-DVRT EC view lacks /NXCOMPAT (DEP)");
            if ((r.PostDllCharacteristics & DllCharHighEntropyVa) == 0) r.BinaryErrors.Add("post-DVRT EC view lacks /HIGHENTROPYVA");

            r.PostExceptionRva = ReadU32(ecImg, optOff + 112 + 3 * 8);
            r.PostExceptionSize = ReadU32(ecImg, optOff + 116 + 3 * 8);
            if (r.PostExceptionRva == 0 || r.PostExceptionSize == 0) {
                r.BinaryErrors.Add("post-DVRT EC view has empty EXCEPTION (.pdata) directory");
            }

            r.PostDelayImportRva = ReadU32(ecImg, optOff + 112 + 13 * 8);
            r.PostDelayImportSize = ReadU32(ecImg, optOff + 116 + 13 * 8);
            if (r.PostDelayImportRva != 0 || r.PostDelayImportSize != 0) {
                r.BinaryErrors.Add("post-DVRT EC view has non-empty DELAY_IMPORT directory");
            }

            // Debug directory (index 6): reject any IMAGE_DEBUG_TYPE_CODEVIEW (type 2 = PDB path leak, F4) and fail closed on malformed/unbounded directories
            uint dbgRva = ReadU32(ecImg, optOff + 112 + 6 * 8);
            uint dbgSize = ReadU32(ecImg, optOff + 116 + 6 * 8);
            if (dbgRva != 0 || dbgSize != 0) {
                if (dbgRva == 0 || dbgSize < 28u || (dbgSize % 28u) != 0u || (ulong)dbgRva + dbgSize > (ulong)sizeOfImage) {
                    r.BinaryErrors.Add("invalid or out-of-bounds DEBUG directory (RVA=0x" + dbgRva.ToString("X") + ", Size=" + dbgSize + ")");
                } else {
                    uint dbgCountU = dbgSize / 28u;
                    if (dbgCountU > 64u) {
                        r.BinaryErrors.Add("DEBUG directory entry count " + dbgCountU + " exceeds 64-entry bound");
                    } else {
                        for (int i = 0; i < (int)dbgCountU; i++) {
                            uint dbgType = ReadU32(ecImg, checked((int)dbgRva + i * 28 + 12));
                            if (dbgType == 2u) r.CodeViewDebugEntries++;
                        }
                        if (r.CodeViewDebugEntries > 0) {
                            r.BinaryErrors.Add("contains " + r.CodeViewDebugEntries + " CodeView PDB debug directory entry(s) (expected /DEBUG:NONE)");
                        }
                    }
                }
            }

            // Dual-view exports
            ParseExports(nativeImg, optOff, (int)numDirs, ranges, false,
                out r.NativeNumberOfFunctions, out r.NativeNumberOfNames, out r.NativeForwarderCount, r.NativeExports, r.BinaryErrors);
            ParseExports(ecImg, optOff, (int)numDirs, ranges, true,
                out r.EcNumberOfFunctions, out r.EcNumberOfNames, out r.EcForwarderCount, r.EcExports, r.BinaryErrors);

            // Post-DVRT imports (index 1)
            uint impRva = ReadU32(ecImg, optOff + 112 + 1 * 8);
            uint impSize = ReadU32(ecImg, optOff + 116 + 1 * 8);
            if (impRva == 0 || impSize < 20) {
                r.BinaryErrors.Add("post-DVRT EC view has empty IMPORT directory");
            } else {
                var dllSet = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                var symSet = new HashSet<string>(StringComparer.Ordinal);
                for (int i = 0; i <= 512; i++) {
                    if (i == 512) {
                        r.BinaryErrors.Add("post-DVRT EC IMPORT descriptor list exceeds 512 entries without terminator");
                        break;
                    }
                    int dOff = checked((int)impRva + i * 20);
                    uint oft = ReadU32(ecImg, dOff);
                    uint ts = ReadU32(ecImg, dOff + 4);
                    uint fc = ReadU32(ecImg, dOff + 8);
                    uint nameRva = ReadU32(ecImg, dOff + 12);
                    uint ft = ReadU32(ecImg, dOff + 16);
                    if (oft == 0 && ts == 0 && fc == 0 && nameRva == 0 && ft == 0) break;
                    string dllName = ReadCString(ecImg, checked((int)nameRva), 256).ToLowerInvariant();
                    if (dllSet.Add(dllName)) r.PostImportedDlls.Add(dllName);
                    uint thunkRva = oft != 0 ? oft : ft;
                    if (thunkRva != 0) {
                        for (int j = 0; j <= 4096; j++) {
                            if (j == 4096) {
                                r.BinaryErrors.Add("post-DVRT EC IMPORT thunk list for '" + dllName + "' exceeds 4096 entries without terminator");
                                break;
                            }
                            ulong thunk = ReadU64(ecImg, checked((int)thunkRva + j * 8));
                            if (thunk == 0) break;
                            if ((thunk & (1UL << 63)) == 0) {
                                int hintNameRva = checked((int)(thunk & 0x7FFFFFFFUL));
                                string symName = ReadCString(ecImg, checked(hintNameRva + 2), 256);
                                if (symSet.Add(symName)) r.PostImportedSymbols.Add(symName);
                            }
                        }
                    }
                }
            }

            // Dual-view TLS callback safety (#145154 guard)
            r.NativeTlsCallbackCount = CheckTlsCallbacks(nativeImg, optOff, (int)numDirs, imageBase, sizeOfImage, ranges, false, r.BinaryErrors);
            r.PostTlsCallbackCount = CheckTlsCallbacks(ecImg, optOff, (int)numDirs, imageBase, sizeOfImage, ranges, true, r.BinaryErrors);
        } catch (Exception ex) {
            r.ArchErrors.Add("ARM64X PE/DVRT parse failed: " + ex.Message);
        }
        return r;
    }
}
'@
}

Section 'shanjie_tip.dll, shanjie_tip32.dll, shanjie-host.exe, shanjie-settings.exe and shanjie-maintain.exe'
$s1AllowedImports = @('kernel32.dll', 'user32.dll', 'gdi32.dll', 'advapi32.dll', 'ntdll.dll', 'comctl32.dll')
$binList = @('shanjie_tip.dll', 'shanjie_tip32.dll', 'shanjie-host.exe', 'shanjie-settings.exe', 'shanjie-maintain.exe')
$tipImports = @{}
foreach ($rel in $binList) {
    if (-not $files.ContainsKey($rel)) { continue }
    $isTip = ($rel -ceq 'shanjie_tip.dll' -or $rel -ceq 'shanjie_tip32.dll')
    $wantMachine = if ($rel -ceq 'shanjie_tip32.dll') { '14C' } else { $expectedMachine }
    $headers = Invoke-Dumpbin '/headers' $files[$rel]
    $machineOk = Check-PeMachine $rel $headers $wantMachine
    $arm64xReport = $null
    if ($Arch -eq 'arm64' -and $rel -ceq 'shanjie_tip.dll') {
        $hasArm64xHeader = [bool](@($headers | Where-Object { $_ -match '^\s*AA64\s+machine\s+\(ARM64\)\s+\(ARM64X\)\s*$' }).Count -eq 1)
        if (-not $hasArm64xHeader) {
            if ($machineOk) {
                Fail 'Arch' "shanjie_tip.dll is plain AA64 without (ARM64X) hybrid header"
            }
        } else {
            $arm64xReport = [ShanjieArm64xInspector]::Inspect($files[$rel])
            if ($arm64xReport.ArchErrors.Count -gt 0) {
                foreach ($ae in $arm64xReport.ArchErrors) { Fail 'Arch' "shanjie_tip.dll: $ae" }
                $arm64xReport = $null
            }
        }
    }
    if (-not $isTip) {
        $sub = @($headers -match 'subsystem \(')
        Write-Host "  $rel`: $($sub -join '; ')"
        if (-not ($headers -match 'subsystem \(Windows GUI\)')) { Fail 'Binaries' "$rel is not a windows-subsystem program" }
        if ($rel -ceq 'shanjie-maintain.exe') {
            if (-not ($headers -match 'Dynamic base')) { Fail 'Binaries' 'shanjie-maintain.exe lacks /DYNAMICBASE (ASLR)' }
            if (-not ($headers -match 'High entropy virtual addresses')) { Fail 'Binaries' 'shanjie-maintain.exe lacks /HIGHENTROPYVA' }
            if (-not ($headers -match 'NX compatible')) { Fail 'Binaries' 'shanjie-maintain.exe lacks /NXCOMPAT (DEP)' }
        }
    } else {
        if (-not ($headers -match 'Dynamic base')) { Fail 'Binaries' "$rel lacks /DYNAMICBASE (ASLR)" }
        if (-not ($headers -match 'NX compatible')) { Fail 'Binaries' "$rel lacks /NXCOMPAT (DEP)" }
        if ($rel -ceq 'shanjie_tip.dll') {
            if (-not ($headers -match 'High entropy virtual addresses')) { Fail 'Binaries' "$rel lacks /HIGHENTROPYVA" }
        } elseif ($rel -ceq 'shanjie_tip32.dll') {
            if ($headers -match '(?i)No structured exception handler') { Fail 'Binaries' "$rel has IMAGE_DLLCHARACTERISTICS_NO_SEH (lacks /SAFESEH)" }
            $loadCfg = Invoke-Dumpbin '/loadconfig' $files[$rel]
            $sehLine = @($loadCfg | Where-Object { $_ -match '^\s*([0-9A-Fa-f]+)\s+Safe Exception Handler Count\b' })
            $sehOk = $false
            if ($sehLine.Count -ge 1 -and ($sehLine[0] -match '^\s*([0-9A-Fa-f]+)\s+Safe Exception Handler Count\b')) {
                $sehCount = [Convert]::ToInt64($Matches[1], 16)
                Write-Host "  $rel`: SafeSEH handler count=$sehCount"
                $sehOk = ($sehCount -gt 0)
            }
            if (-not $sehOk) { Fail 'Binaries' "$rel lacks a non-empty SafeSEH table (/SAFESEH)" }
        }
    }
    $deps = Invoke-Dumpbin '/dependents' $files[$rel]
    $deps | ForEach-Object { Write-Host "  $_" }
    if (-not ($deps -match '(?i)^\s+kernel32\.dll$')) { Fail 'Binaries' "$rel`: no import list read" }
    if ($deps -match '(?i)vcruntime|msvcp|ucrtbase|api-ms-win-crt') { Fail 'Binaries' "$rel imports a C runtime DLL" }
    if ($deps -match '(?i)delay load') { Fail 'Binaries' "$rel has delay-loaded imports" }
    $imports = Invoke-Dumpbin '/imports' $files[$rel]
    if ($imports -match '(?i)delay load') { Fail 'Binaries' "$rel has delay-loaded imports" }
    Check-NetworkDlls 'Binaries' $rel $deps $imports ($rel -ceq 'shanjie-settings.exe')
    $relDlls = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in @($deps) + @($imports)) {
        if ($line -match '(?i)^\s+(\S+\.dll)$') { $null = $relDlls.Add($Matches[1].Trim().ToLowerInvariant()) }
    }
    if ($isTip -or $rel -ceq 'shanjie-host.exe') {
        if ($deps -match '(?i)\bcomctl32\.dll\b' -or $imports -match '(?i)\bcomctl32\.dll\b') {
            Fail 'Binaries' "$rel imports forbidden UI DLL comctl32.dll"
        }
        if ($imports -match '(?i)\bShellExecute(?:Ex)?[AW]\b') {
            Fail 'Binaries' "$rel imports forbidden ShellExecute* symbol"
        }
    }
    if ($isTip) {
        if (-not $relDlls.Contains('d2d1.dll')) { Fail 'Binaries' "$rel does not statically import d2d1.dll" }
        if (-not $relDlls.Contains('dwrite.dll')) { Fail 'Binaries' "$rel does not statically import dwrite.dll" }
        $tipImports[$rel] = $relDlls
    }
    if ($null -ne $arm64xReport) {
        Write-Host ("  shanjie_tip.dll ARM64X: CHPE=v{0} ranges(arm64={1},arm64ec={2},x64={3}) DVRT={4} postMachine=0x{5:X4} entry(native=0x{6:X},ec=0x{7:X}) postDllChars=0x{8:X4} pdata={9}B tls(native={10},ec={11})" -f `
            $arm64xReport.ChpeVersion, $arm64xReport.Arm64RangeCount, $arm64xReport.Arm64EcRangeCount, $arm64xReport.X64RangeCount, `
            $arm64xReport.DvrtFixupsApplied, $arm64xReport.PostMachine, $arm64xReport.NativeEntryPoint, $arm64xReport.PostEntryPoint, `
            $arm64xReport.PostDllCharacteristics, $arm64xReport.PostExceptionSize, $arm64xReport.NativeTlsCallbackCount, $arm64xReport.PostTlsCallbackCount)
        Write-Host ("  shanjie_tip.dll ARM64X post-DVRT imports: {0}" -f ($arm64xReport.PostImportedDlls -join ', '))
        Write-Host ("  shanjie_tip.dll ARM64X exports: native=[{0}] ec=[{1}]" -f ($arm64xReport.NativeExports -join ', '), ($arm64xReport.EcExports -join ', '))
        foreach ($be in $arm64xReport.BinaryErrors) { Fail 'Binaries' "shanjie_tip.dll: $be" }
        # Post-DVRT (x64/ARM64EC) import security gate (F1) + union into WinUI DLL shadowing set
        $ecDllSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($d in $arm64xReport.PostImportedDlls) {
            $null = $ecDllSet.Add($d)
            $null = $tipImports['shanjie_tip.dll'].Add($d)
            if ($d -match '(?i)vcruntime|msvcp|ucrtbase|api-ms-win-crt') {
                Fail 'Binaries' "shanjie_tip.dll (post-DVRT EC view) imports a C runtime DLL $d"
            }
            if ($forbiddenNetDlls -contains $d -or $d -match '^api-ms-win-.*winhttp' -or $d -match '^api-ms-win-net-') {
                Fail 'Binaries' "shanjie_tip.dll (post-DVRT EC view) imports forbidden network DLL $d"
            }
            if ($d -ceq 'comctl32.dll') {
                Fail 'Binaries' "shanjie_tip.dll (post-DVRT EC view) imports forbidden UI DLL comctl32.dll"
            }
        }
        if (-not $ecDllSet.Contains('kernel32.dll')) { Fail 'Binaries' 'shanjie_tip.dll (post-DVRT EC view): missing kernel32.dll import' }
        if (-not $ecDllSet.Contains('d2d1.dll')) { Fail 'Binaries' 'shanjie_tip.dll (post-DVRT EC view) does not statically import d2d1.dll' }
        if (-not $ecDllSet.Contains('dwrite.dll')) { Fail 'Binaries' 'shanjie_tip.dll (post-DVRT EC view) does not statically import dwrite.dll' }
        foreach ($sym in $arm64xReport.PostImportedSymbols) {
            if ($sym -match '(?i)^ShellExecute(?:Ex)?[AW]$') {
                Fail 'Binaries' "shanjie_tip.dll (post-DVRT EC view) imports forbidden ShellExecute* symbol $sym"
            }
        }
        # Closed-world dual-view export validation (F3)
        $wantClosedExports = @('DllGetClassObject', 'DllCanUnloadNow', 'DllRegisterServer', 'DllUnregisterServer', 'SjMarkReleaseIds')
        foreach ($viewPair in @(
            @{ Label = 'native ARM64 view'; Names = $arm64xReport.NativeExports; NF = $arm64xReport.NativeNumberOfFunctions; NN = $arm64xReport.NativeNumberOfNames },
            @{ Label = 'post-DVRT EC view'; Names = $arm64xReport.EcExports; NF = $arm64xReport.EcNumberOfFunctions; NN = $arm64xReport.EcNumberOfNames }
        )) {
            $vl = $viewPair.Label
            if ($viewPair.NF -ne $viewPair.NN) {
                Fail 'Binaries' "shanjie_tip.dll ($vl) has ordinal-only exports (NumberOfFunctions=$($viewPair.NF) != NumberOfNames=$($viewPair.NN))"
            }
            $vSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
            foreach ($s in $viewPair.Names) {
                $null = $vSet.Add($s)
                if ($s -match '^_Dll.*@\d+$') { Fail 'Binaries' "shanjie_tip.dll ($vl) exports decorated stdcall COM symbol $s" }
                if ($s -match '(?i)^shanjie_') { Fail 'Binaries' "shanjie_tip.dll ($vl) exports forbidden core symbol $s" }
                if ($s -ceq 'SjMarkTiming') { Fail 'Binaries' "shanjie_tip.dll ($vl) exports SjMarkTiming (a timing build)" }
                if ($s -ceq 'SjMarkUpdateTest') { Fail 'Binaries' "shanjie_tip.dll ($vl) exports SjMarkUpdateTest (an update-test build)" }
                if ($s -ceq 'SjMarkTestFail') { Fail 'Binaries' "shanjie_tip.dll ($vl) exports SjMarkTestFail (a test-fail build)" }
                if ($wantClosedExports -cnotcontains $s) {
                    Fail 'Binaries' "shanjie_tip.dll ($vl) exports unexpected symbol $s"
                }
            }
            foreach ($reqSym in $wantClosedExports) {
                if (-not $vSet.Contains($reqSym)) {
                    Fail 'Binaries' "shanjie_tip.dll ($vl) missing required export $reqSym"
                }
            }
        }
    }
    if ($rel -ceq 'shanjie-maintain.exe') {
        foreach ($d in $relDlls) {
            $okCoreApi = ($d -match '^api-ms-win-core-') -and ($d -notmatch '^api-ms-win-crt-|^api-ms-win-net-|^api-ms-win-.*winhttp')
            if ($s1AllowedImports -notcontains $d -and -not $okCoreApi) {
                Fail 'Binaries' "shanjie-maintain.exe imports disallowed DLL $d (violates S1 allowlist)"
            }
        }
        $maintainGdi32Symbols = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $inGdi32Section = $false
        foreach ($line in $imports) {
            if ($line -match '(?i)^\s+(\S+\.dll)\s*$') {
                $inGdi32Section = ($Matches[1].Trim().ToLowerInvariant() -eq 'gdi32.dll')
                continue
            }
            if ($line -match '^\s*Summary\s*$') {
                $inGdi32Section = $false
                continue
            }
            if ($inGdi32Section -and $line -match '^\s+(?:[0-9A-Fa-f]+\s+)+([A-Za-z_?@][^\s]*)\s*$') {
                $null = $maintainGdi32Symbols.Add($Matches[1])
            }
        }
        foreach ($sym in @('AddFontMemResourceEx', 'RemoveFontMemResourceEx')) {
            if (-not $maintainGdi32Symbols.Contains($sym)) {
                Fail 'Binaries' "shanjie-maintain.exe does not import gdi32.dll!$sym"
            }
        }
    }
    $exports = Invoke-Dumpbin '/exports' $files[$rel]
    if (-not ($exports -match '\sSjMarkReleaseIds(\s|$)')) { Fail 'Binaries' "$rel has no SjMarkReleaseIds export (not a release-ids build)" }
    if ($exports -match '\sSjMarkTiming(\s|$)') { Fail 'Binaries' "$rel exports SjMarkTiming (a timing build)" }
    if ($exports -match '\sSjMarkUpdateTest(\s|$)') { Fail 'Binaries' "$rel exports SjMarkUpdateTest (an update-test build)" }
    if ($exports -match '\sSjMarkTestFail(\s|$)') { Fail 'Binaries' "$rel exports SjMarkTestFail (a test-fail build)" }
    if ($isTip) {
        $exportNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($line in $exports) {
            if ($line -match '^\s*\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)(?:\s|$)') {
                $sym = $Matches[1]
                $null = $exportNames.Add($sym)
                if ($sym -match '^_Dll.*@\d+$') { Fail 'Binaries' "$rel exports decorated stdcall COM symbol $sym" }
                if ($sym -match '(?i)^shanjie_') { Fail 'Binaries' "$rel exports forbidden core symbol $sym" }
            }
        }
        foreach ($comSym in 'DllGetClassObject', 'DllCanUnloadNow', 'DllRegisterServer', 'DllUnregisterServer') {
            if (-not $exportNames.Contains($comSym)) {
                Fail 'Binaries' "$rel missing exact undecorated COM export $comSym"
            }
        }
    }
    # SHUANGPIN-SCHEME-2 (SEC-08): shanjie-settings.exe links the core (for shanjie_shuangpin_validate) and must not re-export any of its symbols.
    if ($rel -ceq 'shanjie-settings.exe') {
        $settingsCoreExports = 0
        foreach ($line in $exports) {
            if ($line -match '^\s*\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)(?:\s|$)') {
                $sym = $Matches[1]
                if ($sym -match '(?i)^shanjie_') {
                    $settingsCoreExports++
                    Fail 'Binaries' "shanjie-settings.exe exports core symbol $sym"
                }
            }
        }
        Write-Host "  shanjie-settings.exe: $settingsCoreExports shanjie_* exports; size $((Get-Item -LiteralPath $files[$rel]).Length) bytes"
    }
    $wantOrig = if ($isTip) { $rel } else { '' }
    Check-PeVersionInfo 'Binaries' $rel $files[$rel] $msiProductName $msiVersion $wantOrig
}
# WinUI DLL shadowing check: no top-level WinUI payload DLL in InstallDir may share a filename with any static import of shanjie_tip.dll or shanjie_tip32.dll.
$winuiRootDlls = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($wf in $winuiFiles) {
    if ($wf -notlike '*\*' -and $wf -ilike '*.dll') { $null = $winuiRootDlls.Add($wf.ToLowerInvariant()) }
}
foreach ($tipRel in $tipImports.Keys) {
    foreach ($impDll in $tipImports[$tipRel]) {
        if ($winuiRootDlls.Contains($impDll)) {
            Fail 'Binaries' "$tipRel static import '$impDll' collides with WinUI payload DLL in InstallDir (DLL shadowing risk)"
        }
    }
}
# Embedded RT_MANIFEST ID 1 (shanjie-settings.exe, shanjie-maintain.exe) and absence of RT_RCDATA ID 101 (shanjie-maintain.exe).
if ($files.ContainsKey('shanjie-settings.exe') -or $files.ContainsKey('shanjie-maintain.exe')) {
    if (-not ('ShanjieResourceReader' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ShanjieResourceReader {
    private const uint LOAD_LIBRARY_AS_DATAFILE = 0x00000002;
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryExW(string lpLibFileName, IntPtr hFile, uint dwFlags);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool FreeLibrary(IntPtr hModule);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr FindResourceW(IntPtr hModule, IntPtr lpName, IntPtr lpType);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint SizeofResource(IntPtr hModule, IntPtr hResInfo);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LoadResource(IntPtr hModule, IntPtr hResInfo);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LockResource(IntPtr hResData);
    public static byte[] ReadResource(string path, int resId, int resType) {
        IntPtr hMod = LoadLibraryExW(path, IntPtr.Zero, LOAD_LIBRARY_AS_DATAFILE);
        if (hMod == IntPtr.Zero) return null;
        try {
            IntPtr hRes = FindResourceW(hMod, new IntPtr(resId), new IntPtr(resType));
            if (hRes == IntPtr.Zero) return null;
            uint size = SizeofResource(hMod, hRes);
            if (size == 0) return null;
            IntPtr hData = LoadResource(hMod, hRes);
            if (hData == IntPtr.Zero) return null;
            IntPtr ptr = LockResource(hData);
            if (ptr == IntPtr.Zero) return null;
            byte[] buf = new byte[size];
            Marshal.Copy(ptr, buf, 0, (int)size);
            return buf;
        } finally {
            FreeLibrary(hMod);
        }
    }
}
'@
    }
    foreach ($rel in 'shanjie-settings.exe', 'shanjie-maintain.exe') {
        if (-not $files.ContainsKey($rel)) { continue }
        $mBytes = [ShanjieResourceReader]::ReadResource($files[$rel], 1, 24)
        if (-not $mBytes) {
            Fail 'Binaries' "$rel has no embedded RT_MANIFEST ID 1"
        } else {
            try {
                $mText = [Text.Encoding]::UTF8.GetString($mBytes).TrimStart([char]0xFEFF)
                [xml]$mXml = $mText
                $execNodes = @($mXml.SelectNodes("//*[local-name()='requestedExecutionLevel']"))
                if ($execNodes.Count -ne 1) {
                    Fail 'Binaries' "$rel manifest has $($execNodes.Count) requestedExecutionLevel element(s), expected 1"
                } else {
                    $lvl = $execNodes[0].GetAttribute('level')
                    $uia = $execNodes[0].GetAttribute('uiAccess')
                    Write-Host "  $rel manifest: level=$lvl uiAccess=$uia"
                    if ($lvl -cne 'asInvoker' -or $uia -cne 'false') {
                        Fail 'Binaries' "$rel manifest has level='$lvl' uiAccess='$uia', expected asInvoker/false"
                    }
                }
                $ccNodes = @($mXml.SelectNodes("//*[local-name()='assemblyIdentity' and @name='Microsoft.Windows.Common-Controls' and @version='6.0.0.0']"))
                if ($ccNodes.Count -lt 1) {
                    Fail 'Binaries' "$rel manifest does not declare Microsoft.Windows.Common-Controls 6.0.0.0"
                }
                if ($rel -ceq 'shanjie-maintain.exe') {
                    $dpiNodes = @($mXml.SelectNodes("//*[local-name()='dpiAwareness']"))
                    if ($dpiNodes.Count -ne 1 -or $dpiNodes[0].InnerText.Trim() -cne 'PerMonitorV2') {
                        Fail 'Binaries' 'shanjie-maintain.exe manifest does not declare dpiAwareness=PerMonitorV2'
                    }
                    $osNodes = @($mXml.SelectNodes("//*[local-name()='supportedOS' and @Id='{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}']"))
                    if ($osNodes.Count -lt 1) {
                        Fail 'Binaries' 'shanjie-maintain.exe manifest does not declare Win10/11 supportedOS GUID'
                    }
                }
            } catch {
                Fail 'Binaries' "$rel manifest XML parse failed: $($_.Exception.Message)"
            }
        }
    }
    if ($files.ContainsKey('shanjie-maintain.exe')) {
        $rcData101 = [ShanjieResourceReader]::ReadResource($files['shanjie-maintain.exe'], 101, 10)
        if ($null -ne $rcData101) {
            Fail 'Binaries' 'shanjie-maintain.exe must NOT contain RT_RCDATA ID 101 (embedded MSI belongs only to setup.exe)'
        }
    }
    foreach ($rel in 'shanjie-host.exe', 'shanjie-settings.exe', 'shanjie-maintain.exe') {
        if (-not $files.ContainsKey($rel)) { continue }
        $icoBytes = [ShanjieResourceReader]::ReadResource($files[$rel], 1, 14)
        if (-not $icoBytes -or $icoBytes.Length -lt 6) {
            Fail 'Binaries' "$rel has no embedded RT_GROUP_ICON ID 1"
        } else {
            $icoRes = [BitConverter]::ToUInt16($icoBytes, 0)
            $icoType = [BitConverter]::ToUInt16($icoBytes, 2)
            $icoCount = [BitConverter]::ToUInt16($icoBytes, 4)
            Write-Host "  $rel RT_GROUP_ICON(1): count=$icoCount bytes=$($icoBytes.Length)"
            if ($icoRes -ne 0 -or $icoType -ne 1 -or $icoCount -ne 8 -or $icoBytes.Length -ne (6 + $icoCount * 14)) {
                Fail 'Binaries' "$rel RT_GROUP_ICON(1) invalid: reserved=$icoRes type=$icoType count=$icoCount len=$($icoBytes.Length)"
            }
        }
    }
}

# installer-ca.dll: the only DLL in the Binary table; its static imports in the list; no delay-load; the five exports.
Section 'Binary table and installer-ca.dll'
$allowedImports = @('msi.dll', 'kernel32.dll', 'user32.dll', 'advapi32.dll', 'imm32.dll', 'ntdll.dll')
$caPath = $null
foreach ($b in Nodes '//w:Binary') {
    $id = Attr $b 'Id'
    $path = Extracted $b
    if (-not $path -or -not (Test-Path -LiteralPath $path -PathType Leaf)) { Fail 'Binary' "$id was not extracted"; continue }
    $head = [byte[]]::new(2)
    $fs = [IO.File]::OpenRead($path); try { $null = $fs.Read($head, 0, 2) } finally { $fs.Dispose() }
    $pe = $head[0] -eq 0x4D -and $head[1] -eq 0x5A
    Write-Host "$id  PE=$pe  $path"
    if ($pe -and $id -cne 'InstallerCa') { Fail 'Binary' "$id is a program (MZ); the only custom action DLL may be InstallerCa" }
    if ($id -ceq 'InstallerCa') { $caPath = $path }
}
# The two dialog bitmaps are ours (shanjie.wxs WixVariable WixUIBannerBmp / WixUIDialogBmp), not WiX's: the Binary rows hold the repository's files byte for byte.
foreach ($pair in @(@('WixUI_Bmp_Banner', 'banner.bmp'), @('WixUI_Bmp_Dialog', 'dialog.bmp'))) {
    $bin = @(Nodes "//w:Binary[@Id='$($pair[0])']")
    $want = Join-Path $Repo "windows\installer\assets\$($pair[1])"
    if ($bin.Count -ne 1) { Fail 'Binary' "expected 1 Binary $($pair[0]), found $($bin.Count)"; continue }
    $path = Extracted $bin[0]
    if (-not $path -or -not (Test-Path -LiteralPath $path -PathType Leaf)) { Fail 'Binary' "$($pair[0]) was not extracted"; continue }
    $gotHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash
    $wantHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $want).Hash
    Write-Host "$($pair[0])  $gotHash  (windows/installer/assets/$($pair[1]) $wantHash)"
    if ($gotHash -cne $wantHash) { Fail 'Binary' "$($pair[0]) is not windows/installer/assets/$($pair[1]) (SHA-256 $gotHash, expected $wantHash)" }
}
if (-not $caPath) { Fail 'Binary' 'no InstallerCa' }
else {
    $caHeaders = Invoke-Dumpbin '/headers' $caPath
    $null = Check-PeMachine 'Binary/InstallerCa' $caHeaders
    $deps = Invoke-Dumpbin '/dependents' $caPath
    $deps | ForEach-Object { Write-Host "  $_" }
    $dlls = @($deps | Where-Object { $_ -match '(?i)^\s+\S+\.dll$' } | ForEach-Object { $_.Trim().ToLowerInvariant() })
    if ($dlls.Count -eq 0) { Fail 'Binary' 'installer-ca.dll: no import list read' }
    foreach ($d in $dlls) { if ($allowedImports -notcontains $d -and $d -notmatch '^api-ms-win-') { Fail 'Binary' "installer-ca.dll imports $d, which is not in the list" } }
    if ($deps -match '(?i)delay load') { Fail 'Binary' 'installer-ca.dll has delay-loaded imports' }
    $caImports = Invoke-Dumpbin '/imports' $caPath
    if ($caImports -match '(?i)delay load') { Fail 'Binary' 'installer-ca.dll has delay-loaded imports' }
    Check-NetworkDlls 'Binary' 'installer-ca.dll' $deps $caImports $false
    $exports = Invoke-Dumpbin '/exports' $caPath
    foreach ($e in 'AskKeep', 'KillHost', 'InstallTipLayout', 'DeleteSettings', 'DeleteMemory') { if (-not ($exports -match "\s$e(\s|$)")) { Fail 'Binary' "installer-ca.dll does not export $e" } }
    if ($exports -match '\sSjMarkTiming(\s|$)') { Fail 'Binary' 'installer-ca.dll exports SjMarkTiming (a timing build)' }
    if ($exports -match '\sSjMarkUpdateTest(\s|$)') { Fail 'Binary' 'installer-ca.dll exports SjMarkUpdateTest (an update-test build)' }
    if ($exports -match '\sSjMarkTestFail(\s|$)') { Fail 'Binary' 'installer-ca.dll exports SjMarkTestFail (a test-fail build)' }
    Check-PeVersionInfo 'Binary' 'installer-ca.dll' $caPath $msiProductName $msiVersion
}
foreach ($ca in Nodes '//w:CustomAction[@BinaryKey]') {
    if ((Attr $ca 'BinaryKey') -cne 'InstallerCa') { Fail "CustomAction $(Attr $ca 'Id')" "runs from Binary $(Attr $ca 'BinaryKey')" }
}

# ---- custom actions: exactly these rows ----
# Attributes with their default value are dropped on both sides before comparing (dark may or may not write a default).
$defaults = @{ Execute = 'immediate'; Return = 'check'; Impersonate = 'yes'; TerminalServerAware = 'no'; HideTarget = 'no' }
$regsvr = '"[System64Folder]regsvr32.exe"'
$regsvr32 = '"[SystemFolder]regsvr32.exe"'
$expectedCa = [ordered]@{
    AskKeep            = @{ BinaryKey = 'InstallerCa'; DllEntry = 'AskKeep' }
    SetKEEPSETTINGS    = @{ Property = 'KEEPSETTINGS'; Value = '1' }
    SetKEEPMEMORY      = @{ Property = 'KEEPMEMORY'; Value = '1' }
    UnregisterRollback = @{ Directory = $installId; ExeCommand = "$regsvr /s `"[#FTipDll]`""; Execute = 'rollback'; Impersonate = 'no'; Return = 'ignore' }
    Unregister         = @{ Directory = $installId; ExeCommand = "$regsvr /s /u `"[#FTipDll]`""; Execute = 'deferred'; Impersonate = 'no'; Return = 'ignore' }
    SetKillHost        = @{ Property = 'KillHost'; Value = '[#FHost]' }
    KillHost           = @{ BinaryKey = 'InstallerCa'; DllEntry = 'KillHost'; Execute = 'deferred'; Impersonate = 'no'; Return = 'ignore' }
    RegisterRollback   = @{ Directory = $installId; ExeCommand = "$regsvr /s /u `"[#FTipDll]`""; Execute = 'rollback'; Impersonate = 'no'; Return = 'ignore' }
    Register           = @{ Directory = $installId; ExeCommand = "$regsvr /s `"[#FTipDll]`""; Execute = 'deferred'; Impersonate = 'no'; Return = 'check' }
    InstallTipLayout   = @{ BinaryKey = 'InstallerCa'; DllEntry = 'InstallTipLayout'; Execute = 'deferred'; Impersonate = 'yes'; TerminalServerAware = 'yes'; Return = 'ignore' }
    DeleteSettings     = @{ BinaryKey = 'InstallerCa'; DllEntry = 'DeleteSettings'; Execute = 'deferred'; Impersonate = 'yes'; TerminalServerAware = 'yes'; Return = 'ignore' }
    DeleteMemory       = @{ BinaryKey = 'InstallerCa'; DllEntry = 'DeleteMemory'; Execute = 'deferred'; Impersonate = 'yes'; TerminalServerAware = 'yes'; Return = 'ignore' }
    StartHost          = @{ Directory = $installId; ExeCommand = '"[#FHost]" --resident --logon'; Return = 'asyncNoWait' }
    UnregisterRollback32 = @{ Directory = $installId; ExeCommand = "$regsvr32 /s `"[#FTipDll32]`""; Execute = 'rollback'; Impersonate = 'no'; Return = 'ignore' }
    Unregister32         = @{ Directory = $installId; ExeCommand = "$regsvr32 /s /u `"[#FTipDll32]`""; Execute = 'deferred'; Impersonate = 'no'; Return = 'ignore' }
    RegisterRollback32   = @{ Directory = $installId; ExeCommand = "$regsvr32 /s /u `"[#FTipDll32]`""; Execute = 'rollback'; Impersonate = 'no'; Return = 'ignore' }
    Register32           = @{ Directory = $installId; ExeCommand = "$regsvr32 /s `"[#FTipDll32]`""; Execute = 'deferred'; Impersonate = 'no'; Return = 'check' }
}
function Normalised([hashtable]$h) {
    $o = @{}
    foreach ($k in $h.Keys) { if (-not ($defaults.ContainsKey($k) -and $defaults[$k] -ceq $h[$k])) { $o[$k] = $h[$k] } }
    $o
}
$actual = @{}
foreach ($ca in Nodes '//w:CustomAction') {
    $h = @{}
    foreach ($a in $ca.Attributes) { if ($a.Name -ne 'Id') { $h[$a.Name] = $a.Value } }
    $actual[(Attr $ca 'Id')] = Normalised $h
}
foreach ($id in $expectedCa.Keys) {
    if (-not $actual.ContainsKey($id)) { Fail "CustomAction $id" 'missing'; continue }
    $want = Normalised $expectedCa[$id]
    $got = $actual[$id]
    foreach ($k in @($want.Keys) + @($got.Keys) | Sort-Object -Unique) {
        $wv = if ($want.ContainsKey($k)) { $want[$k] } else { "(default $($defaults[$k]))" }
        $gv = if ($got.ContainsKey($k)) { $got[$k] } else { "(default $($defaults[$k]))" }
        if ($wv -cne $gv) { Fail "CustomAction $id" "$k is $gv, expected $wv" }
    }
}
foreach ($id in $actual.Keys) { if (-not $expectedCa.Contains($id)) { Fail "CustomAction $id" 'not in the table (unexpected custom action)' } }

# ---- sequences ----
function Entries([string]$Seq) {
    foreach ($n in Nodes "//w:$Seq/*") {
        $name = switch ($n.LocalName) { 'Custom' { Attr $n 'Action' } 'Show' { Attr $n 'Dialog' } default { $n.LocalName } }
        [pscustomobject]@{ Name = $name; Custom = ($n.LocalName -eq 'Custom'); Sequence = (Attr $n 'Sequence'); Condition = $n.InnerText.Trim() }
    }
}
foreach ($seq in 'InstallUISequence', 'AdminExecuteSequence', 'AdminUISequence', 'AdvertiseExecuteSequence') {
    foreach ($e in @(Entries $seq | Where-Object Custom)) { Fail $seq "has the custom action $($e.Name); custom actions are only in InstallExecuteSequence (and StartHost on the exit dialog)" }
}
$exec = @(Entries 'InstallExecuteSequence')
foreach ($e in $exec) { if (-not $e.Sequence) { Fail 'InstallExecuteSequence' "$($e.Name) has no sequence number" } }
$exec = @($exec | Where-Object Sequence | Sort-Object { [int]$_.Sequence })
$expectedConditions = [ordered]@{
    AskKeep            = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE AND (UILevel=3 OR UILevel=4) AND KEEPSETTINGS="" AND KEEPMEMORY=""'
    SetKEEPSETTINGS    = 'KEEPSETTINGS<>"0"'
    SetKEEPMEMORY      = 'KEEPMEMORY<>"0"'
    UnregisterRollback = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE'
    Unregister         = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE'
    SetKillHost        = 'REMOVE="ALL" OR REINSTALL<>""'
    KillHost           = 'REMOVE="ALL" OR REINSTALL<>""'
    RegisterRollback   = 'NOT Installed AND NOT WIX_UPGRADE_DETECTED'
    Register           = 'NOT REMOVE="ALL"'
    InstallTipLayout   = 'NOT Installed AND NOT WIX_UPGRADE_DETECTED'
    DeleteSettings     = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE AND KEEPSETTINGS="0"'
    DeleteMemory       = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE AND KEEPMEMORY="0"'
    UnregisterRollback32 = 'REMOVE="ALL"'
    Unregister32         = 'REMOVE="ALL"'
    RegisterRollback32   = 'NOT Installed'
    Register32           = 'NOT REMOVE="ALL"'
}
$customs = @($exec | Where-Object Custom)
foreach ($id in $expectedConditions.Keys) {
    $rows = @($customs | Where-Object Name -ceq $id)
    if ($rows.Count -ne 1) { Fail "InstallExecuteSequence $id" "scheduled $($rows.Count) times, expected once"; continue }
    if ($rows[0].Condition -cne $expectedConditions[$id]) { Fail "InstallExecuteSequence $id" "condition is '$($rows[0].Condition)', expected '$($expectedConditions[$id])'" }
}
foreach ($c in $customs) { if (-not $expectedConditions.Contains($c.Name)) { Fail "InstallExecuteSequence $($c.Name)" 'not in the table (unexpected scheduled action)' } }
# Positions: each chain is consecutive in the sequence.
$order = @($exec | ForEach-Object Name)
$unregisterChain = @('UnregisterRollback32', 'Unregister32', 'UnregisterRollback', 'Unregister', 'SetKillHost', 'KillHost', 'RemoveFiles')
$registerChain = @('InstallFiles', 'RegisterRollback', 'Register', 'RegisterRollback32', 'Register32', 'InstallTipLayout')
foreach ($chain in @(
        @('InstallValidate', 'AskKeep', 'SetKEEPSETTINGS', 'SetKEEPMEMORY'),
        $unregisterChain,
        $registerChain,
        @('DeleteSettings', 'DeleteMemory', 'InstallFinalize'))) {
    $i = [array]::IndexOf($order, $chain[0])
    for ($k = 1; $k -lt $chain.Count; $k++) {
        $j = [array]::IndexOf($order, $chain[$k])
        if ($i -lt 0 -or $j -ne $i + $k) { Fail "InstallExecuteSequence $($chain[$k])" "not right after $($chain[$k - 1]) (expected the run $($chain -join ' > '))" }
    }
}

# ---- the one action a dialog starts ----
$doActions = @(Nodes '//w:Publish[@Event="DoAction"]')
foreach ($p in $doActions) {
    $dialog = Attr $p 'Dialog'; if (-not $dialog -and $p.ParentNode.ParentNode.LocalName -eq 'Dialog') { $dialog = Attr $p.ParentNode.ParentNode 'Id' }
    $control = Attr $p 'Control'; if (-not $control -and $p.ParentNode.LocalName -eq 'Control') { $control = Attr $p.ParentNode 'Id' }
    $where = "$dialog/$control DoAction $(Attr $p 'Value') condition '$($p.InnerText.Trim())'"
    Write-Host "DoAction: $where"
    if ($dialog -cne 'ExitDialog' -or $control -cne 'Finish' -or (Attr $p 'Value') -cne 'StartHost') { Fail 'DoAction' "unexpected: $where" }
    elseif ($p.InnerText.Trim() -cne 'NOT Installed OR WixUI_InstallMode="Repair"') { Fail 'DoAction' "ExitDialog/Finish StartHost has condition '$($p.InnerText.Trim())', expected 'NOT Installed OR WixUI_InstallMode=""Repair""'" }
}
if ($doActions.Count -ne 1) { Fail 'DoAction' "$($doActions.Count) DoAction events, expected exactly one (ExitDialog/Finish StartHost)" }

# ---- dialogs ----
$dialogIds = @(Nodes '//w:Dialog' | ForEach-Object { Attr $_ 'Id' })
foreach ($d in 'LicenseAgreementDlg', 'WelcomeEulaDlg', 'InstallDirDlg', 'BrowseDlg', 'InvalidDirDlg', 'CustomizeDlg', 'SetupTypeDlg', 'FeaturesDlg', 'MsiRMFilesInUse', 'MaintenanceTypeDlg') {
    if ($dialogIds -ccontains $d) { Fail 'Dialogs' "has $d" }
}
if ($dialogIds -cnotcontains 'FilesInUse') { Fail 'Dialogs' 'has no FilesInUse (the full UI shows error 2803 without it)' }
else {
    $fiuList = @(Nodes "//w:Dialog[@Id='FilesInUse']/w:Control[@Id='List']")
    if ($fiuList.Count -ne 1 -or (Attr $fiuList[0] 'Type') -cne 'ListBox' -or (Attr $fiuList[0] 'Property') -cne 'FileInUseProcess') {
        Fail 'Dialogs' 'FilesInUse/List must be a ListBox bound to FileInUseProcess'
    }
    $fiuText = @(Nodes "//w:Dialog[@Id='FilesInUse']/w:Control[@Id='Text']")
    if ($fiuText.Count -ne 1) {
        Fail 'Dialogs' 'FilesInUse has no Text control'
    } else {
        $ft = Attr $fiuText[0] 'Text'
        if (-not $ft) { $ft = $fiuText[0].InnerText }
        if ($ft -notmatch '忽略' -or $ft -notmatch '兩次') {
            Fail 'Dialogs' "FilesInUse/Text must explain clicking Ignore twice on upgrade (got '$ft')"
        }
    }
    $fiuEndEvents = @(Nodes '//w:Publish[@Event="EndDialog"]')
    function Has-FiuEndEvent([string]$ctrlId, [string]$val) {
        foreach ($p in $fiuEndEvents) {
            $dlg = Attr $p 'Dialog'; if (-not $dlg -and $p.ParentNode.ParentNode.LocalName -eq 'Dialog') { $dlg = Attr $p.ParentNode.ParentNode 'Id' }
            $ctl = Attr $p 'Control'; if (-not $ctl -and $p.ParentNode.LocalName -eq 'Control') { $ctl = Attr $p.ParentNode 'Id' }
            if ($dlg -ceq 'FilesInUse' -and $ctl -ceq $ctrlId -and (Attr $p 'Value') -ceq $val -and $p.InnerText.Trim() -ceq '1') { return $true }
        }
        return $false
    }
    foreach ($spec in @(
            @{ Id = 'Ignore'; Val = 'Ignore'; WantDefault = $true;  WantCancel = $false },
            @{ Id = 'Retry';  Val = 'Retry';  WantDefault = $false; WantCancel = $false },
            @{ Id = 'Exit';   Val = 'Exit';   WantDefault = $false; WantCancel = $true })) {
        $btn = @(Nodes "//w:Dialog[@Id='FilesInUse']/w:Control[@Id='$($spec.Id)']")
        if ($btn.Count -ne 1 -or (Attr $btn[0] 'Type') -cne 'PushButton') {
            Fail 'Dialogs' "FilesInUse/$($spec.Id) PushButton missing"
            continue
        }
        $isDef = (Attr $btn[0] 'Default') -ceq 'yes'
        if ($isDef -ne $spec.WantDefault) {
            Fail 'Dialogs' "FilesInUse/$($spec.Id) Default='$(Attr $btn[0] 'Default')', expected Default=$($spec.WantDefault)"
        }
        $isCan = (Attr $btn[0] 'Cancel') -ceq 'yes'
        if ($isCan -ne $spec.WantCancel) {
            Fail 'Dialogs' "FilesInUse/$($spec.Id) Cancel='$(Attr $btn[0] 'Cancel')', expected Cancel=$($spec.WantCancel)"
        }
        if (-not (Has-FiuEndEvent $spec.Id $spec.Val)) {
            Fail 'Dialogs' "FilesInUse/$($spec.Id) missing EndDialog='$($spec.Val)' event"
        }
    }
}
# What the two check boxes of KeepDlg say: unticked, KEEPMEMORY=0 also deletes the words the user added.
foreach ($spec in @(@{ Id = 'KeepSettings'; Text = '保留設定' }, @{ Id = 'KeepMemory'; Text = '保留選字記憶與自訂詞' })) {
    $box = @(Nodes "//w:Dialog[@Id='KeepDlg']/w:Control[@Id='$($spec.Id)']")
    if ($box.Count -ne 1 -or (Attr $box[0] 'Type') -cne 'CheckBox') { Fail 'Dialogs' "KeepDlg/$($spec.Id) CheckBox missing"; continue }
    $bt = Attr $box[0] 'Text'
    if (-not $bt) { $bt = @(Nodes 'w:Text' $box[0] | ForEach-Object { $_.InnerText }) -join '' }
    if ($bt.Trim() -cne $spec.Text) { Fail 'Dialogs' "KeepDlg/$($spec.Id) says '$bt', expected '$($spec.Text)'" }
}
foreach ($c in Nodes '//w:Control') {
    if (@('SelectionTree', 'DirectoryCombo', 'DirectoryList', 'PathEdit', 'ScrollableText') -contains (Attr $c 'Type')) {
        Fail 'Dialogs' "control $(Attr $c.ParentNode 'Id')/$(Attr $c 'Id') is a $(Attr $c 'Type') (feature tree, folder browsing or licence text)"
    }
}
# The exit page's sentence: shown by WiX's OptionalText control only when NOT Installed (the whole condition, as shanjie.wxs gets it from WiX).
$finishText = '善解輸入法已經裝好。首次安裝可直接切輸入法使用；若為升級，請重開已開啟的程式或登出再登入。'
$optional = @(Nodes "//w:Dialog[@Id='ExitDialog']/w:Control[@Id='OptionalText']")
if ($optional.Count -ne 1) { Fail 'Dialogs' 'ExitDialog has no OptionalText control' }
elseif (-not (@(Nodes "w:Condition[@Action='show']" $optional[0]) | Where-Object { $_.InnerText.Trim() -ceq 'WIXUI_EXITDIALOGOPTIONALTEXT AND NOT Installed' })) { Fail 'Dialogs' 'ExitDialog/OptionalText is not shown only when NOT Installed' }

# ---- components: closed-world scope and KeyPath audit (no overlap with [Registry] on CRun or [Shortcut] on CSettings) ----
Section 'Component'
$installSubtree = @('InstallDir', 'DataDir', 'LexiconDir', 'PacksDir', 'LmDir', 'OpenccDir', 'LicensesDir') + @($winuiDirIds)
$allComponents = @(Nodes '//w:Component')
foreach ($c in $allComponents) {
    $cid = Attr $c 'Id'
    $ancDirs = [Collections.Generic.List[string]]::new()
    for ($p = $c.ParentNode; $p -is [Xml.XmlElement]; $p = $p.ParentNode) {
        if ($p.LocalName -eq 'Directory') { $ancDirs.Add((Attr $p 'Id')) }
    }
    $inInstallSubtree = $false
    if ($ancDirs.Count -gt 0) {
        if ($installId -and ($ancDirs -ccontains $installId)) { $inInstallSubtree = $true }
    } else {
        $dirAttr = Attr $c 'Directory'
        if ($dirAttr -and ($installSubtree -ccontains $dirAttr)) { $inInstallSubtree = $true }
    }
    if (-not $inInstallSubtree) {
        Fail 'Component' "Component '$cid' is outside the InstallDir subtree"
    }
    if ((Attr $c 'Win64') -cne 'yes') {
        Fail 'Component' "Component '$cid' has Win64='$(Attr $c 'Win64')', expected explicit 'yes'"
    }
    if ((Attr $c 'KeyPath') -ceq 'yes') {
        Fail 'Component' "Component '$cid' must not set KeyPath='yes' on Component"
    }
    if (@('CRun', 'CArp', 'CToastActivator') -cnotcontains $cid) {
        $regNodes = @(Nodes './/w:RegistryValue|.//w:RegistryKey' $c)
        if ($regNodes.Count -gt 0) {
            Fail 'Component' "Component '$cid' has $($regNodes.Count) registry element(s) (only CRun/CArp/CToastActivator may)"
        }
    }
    if ($cid -cne 'CSettings') {
        $scNodes = @(Nodes './/w:Shortcut' $c)
        if ($scNodes.Count -gt 0) {
            Fail 'Component' "Component '$cid' has $($scNodes.Count) Shortcut element(s) (only CSettings may)"
        }
    }
    $compFiles = @(Nodes 'w:File' $c)
    if (@('CRun', 'CArp', 'CToastActivator') -ccontains $cid) {
        if ($compFiles.Count -ne 0) {
            Fail 'Component' "$cid has $($compFiles.Count) File element(s), expected 0"
        }
    } else {
        $kpFiles = @($compFiles | Where-Object { (Attr $_ 'KeyPath') -ceq 'yes' })
        if ($compFiles.Count -ne 1 -or $kpFiles.Count -ne 1) {
            Fail 'Component' "Component '$cid' has $($compFiles.Count) File(s) ($($kpFiles.Count) with KeyPath='yes'), expected 1 File with KeyPath='yes'"
        }
    }
}
Write-Host "Checked $($allComponents.Count) Component element(s)"

# ---- shortcut: exact 1 per-machine non-advertised Start Menu shortcut under CSettings ----
Section 'Shortcut'
$shortcuts = @(Nodes '//w:Shortcut')
$shortcuts | ForEach-Object { Write-Host $_.OuterXml }
if ($shortcuts.Count -ne 1) {
    Fail 'Shortcut' "expected 1 Shortcut element, found $($shortcuts.Count)"
} else {
    $sc = $shortcuts[0]
    $p = $sc.ParentNode
    $parentOk = ($p.LocalName -eq 'Component' -and (Attr $p 'Id') -ceq 'CSettings') -or
                ($p.LocalName -eq 'File' -and (Attr $p 'Id') -ceq 'FSettings' -and $p.ParentNode.LocalName -eq 'Component' -and (Attr $p.ParentNode 'Id') -ceq 'CSettings')
    if (-not $parentOk) {
        Fail 'Shortcut' "Shortcut parent is $($p.LocalName)[@Id='$(Attr $p 'Id')'], expected Component[@Id='CSettings'] or File[@Id='FSettings'] inside CSettings"
    }
    $allowedShortcutAttrs = @('Id', 'Directory', 'Name', 'ShortName', 'Target', 'WorkingDirectory', 'Advertise')
    foreach ($a in $sc.Attributes) {
        if ($allowedShortcutAttrs -cnotcontains $a.Name) {
            Fail 'Shortcut' "unexpected attribute '$($a.Name)'='$($a.Value)' on Shortcut"
        }
    }
    if ((Attr $sc 'Id') -cne 'StartMenuSettings') { Fail 'Shortcut' "Id is '$(Attr $sc 'Id')', expected 'StartMenuSettings'" }
    if ((Attr $sc 'Directory') -cne 'ProgramMenuFolder') { Fail 'Shortcut' "Directory is '$(Attr $sc 'Directory')', expected 'ProgramMenuFolder'" }
    if ((Attr $sc 'Name') -cne '善解輸入法設定') { Fail 'Shortcut' "Name is '$(Attr $sc 'Name')', expected '善解輸入法設定'" }
    $sn = Attr $sc 'ShortName'
    if ($null -ne $sn -and $sn -cnotmatch '^[A-Za-z0-9_~-]{1,8}(\.[A-Za-z0-9_~-]{1,3})?$') {
        Fail 'Shortcut' "ShortName '$sn' does not match 8.3 pattern"
    }
    if ((Attr $sc 'Target') -cne '[#FSettings]') { Fail 'Shortcut' "Target is '$(Attr $sc 'Target')', expected '[#FSettings]'" }
    if (-not $installId -or (Attr $sc 'WorkingDirectory') -cne $installId) { Fail 'Shortcut' "WorkingDirectory is '$(Attr $sc 'WorkingDirectory')', expected '$installId'" }
    $adv = Attr $sc 'Advertise'
    if ($null -ne $adv -and $adv -cne 'no') { Fail 'Shortcut' "Advertise is '$adv', expected absent or 'no'" }
}

# Closed-world ShortcutProperty check (S8-SEC-07): allowlist ONLY the 2 exact properties on StartMenuSettings.
$expectedScProps = [ordered]@{
    'System.AppUserModel.ID'                  = 'com.nyanako.inputmethod.shanjie'
    'System.AppUserModel.ToastActivatorCLSID' = '{8F2D6B14-3C79-4A85-B621-9D4E7F0C2A83}'
}
$allScProps = @(Nodes '//w:ShortcutProperty')
if ($allScProps.Count -ne 2) {
    Fail 'Shortcut' "expected 2 ShortcutProperty elements, found $($allScProps.Count)"
}
$seenScProps = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($sp in $allScProps) {
    if ($sp.ParentNode.LocalName -cne 'Shortcut' -or (Attr $sp.ParentNode 'Id') -cne 'StartMenuSettings') {
        Fail 'Shortcut' "ShortcutProperty outside StartMenuSettings: $($sp.OuterXml)"
        continue
    }
    foreach ($a in $sp.Attributes) {
        if (@('Id', 'Key', 'Value') -cnotcontains $a.Name) {
            Fail 'Shortcut' "unexpected attribute '$($a.Name)'='$($a.Value)' on ShortcutProperty"
        }
    }
    $k = Attr $sp 'Key'
    $v = Attr $sp 'Value'
    if (-not $expectedScProps.Contains($k)) {
        Fail 'Shortcut' "unexpected ShortcutProperty Key='$k' Value='$v'"
        continue
    }
    if (-not $seenScProps.Add($k)) {
        Fail 'Shortcut' "duplicate ShortcutProperty Key='$k'"
        continue
    }
    if ($v -cne $expectedScProps[$k]) {
        Fail 'Shortcut' "ShortcutProperty '$k' has Value='$v', expected '$($expectedScProps[$k])'"
    }
}
foreach ($ek in $expectedScProps.Keys) {
    if (-not $seenScProps.Contains($ek)) { Fail 'Shortcut' "missing expected ShortcutProperty '$ek'" }
}

# ---- no COM classes, file associations, self-registration, or other forbidden tables; no files or folders made or removed outside the install ----
foreach ($t in 'Class', 'Extension', 'RemoveFile', 'RemoveFolder', 'CreateFolder',
               'CopyFile', 'IniFile', 'RemoveIniFile', 'Environment', 'ServiceInstall', 'ServiceControl',
               'LockPermission', 'Permission', 'Icon', 'ProgId', 'MIME', 'Verb',
               'TypeLib', 'AppId', 'PublishComponent', 'ReserveCost', 'Registry') {
    $n = @(Nodes "//w:$t")
    if ($n.Count -gt 0) { Fail $t "$($n.Count) $t element(s): $($n[0].OuterXml)" }
}

# ---- registry: the Run value + the 8 64-bit ARP rows (WIN-W11 S4) + the 64-bit Toast COM LocalServer32 row (S8-SEC-07) ----
$arpKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Shanjie'
$toastClsidKey = 'SOFTWARE\Classes\CLSID\{8F2D6B14-3C79-4A85-B621-9D4E7F0C2A83}\LocalServer32'
$expectedReg = [ordered]@{
    "HKLM|Software\Microsoft\Windows\CurrentVersion\Run|Shanjie" = @{ Type = 'string'; Value = "`"[$installId]shanjie-host.exe`" --resident --logon" }
    "HKLM|$arpKey|DisplayName"                                   = @{ Type = 'string'; Value = '善解輸入法' }
    "HKLM|$arpKey|DisplayVersion"                                = @{ Type = 'string'; Value = $msiVersion }
    "HKLM|$arpKey|Publisher"                                     = @{ Type = 'string'; Value = '善解輸入法' }
    "HKLM|$arpKey|UninstallString"                               = @{ Type = 'string'; Value = "`"[$installId]shanjie-maintain.exe`" --uninstall" }
    "HKLM|$arpKey|ModifyPath"                                    = @{ Type = 'string'; Value = "`"[$installId]shanjie-maintain.exe`" --modify" }
    "HKLM|$arpKey|QuietUninstallString"                          = @{ Type = 'string'; Value = "`"[$installId]shanjie-maintain.exe`" --uninstall --quiet" }
    "HKLM|$arpKey|NoRepair"                                      = @{ Type = 'integer'; Value = '0' }
    "HKLM|$arpKey|NoModify"                                      = @{ Type = 'integer'; Value = '0' }
    "HKLM|$toastClsidKey|"                                       = @{ Type = 'string'; Value = "`"[$installId]shanjie-settings.exe`" --toast-activated" }
}
$seenReg = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$values = @(Nodes '//w:RegistryValue')
foreach ($v in $values) {
    $root = Attr $v 'Root'; $key = Attr $v 'Key'
    if ($v.ParentNode.LocalName -eq 'RegistryKey') {
        if (-not $root) { $root = Attr $v.ParentNode 'Root' }
        $pk = Attr $v.ParentNode 'Key'; if ($pk) { $key = if ($key) { "$pk\$key" } else { $pk } }
    }
    $name = Attr $v 'Name'
    $type = Attr $v 'Type'
    $val = Attr $v 'Value'
    $desc = "Root=$root Key=$key Name=$name Type=$type Value=$val"
    $idKey = "$root|$key|$name"
    if (-not $expectedReg.Contains($idKey)) {
        Fail 'Registry' "unexpected row: $desc"
        continue
    }
    if (-not $seenReg.Add($idKey)) {
        Fail 'Registry' "duplicate row: $desc"
        continue
    }
    $want = $expectedReg[$idKey]
    if ($type -cne $want.Type -or $val -cne $want.Value) {
        Fail 'Registry' "row mismatch ($desc), expected Type=$($want.Type) Value=$($want.Value)"
    }
    if ($key -ceq $arpKey) {
        # Ensure ARP rows live in a 64-bit component (never Win64="no").
        $comp = $v.ParentNode
        while ($null -ne $comp -and $comp.LocalName -ne 'Component') { $comp = $comp.ParentNode }
        if ($null -eq $comp -or (Attr $comp 'Win64') -ceq 'no') {
            Fail 'Registry' "ARP row $name is not in a 64-bit Component"
        }
    }
    if ($key -ceq $toastClsidKey) {
        # Ensure Toast LocalServer32 row lives in 64-bit Component CToastActivator (`S8-SEC-07`).
        $comp = $v.ParentNode
        while ($null -ne $comp -and $comp.LocalName -ne 'Component') { $comp = $comp.ParentNode }
        if ($null -eq $comp -or (Attr $comp 'Id') -cne 'CToastActivator' -or (Attr $comp 'Win64') -cne 'yes') {
            Fail 'Registry' "Toast LocalServer32 row is not in 64-bit Component CToastActivator"
        }
    }
}
foreach ($k in $expectedReg.Keys) {
    if (-not $seenReg.Contains($k)) { Fail 'Registry' "missing expected registry row: $k" }
}
foreach ($t in 'RemoveRegistryKey', 'RemoveRegistryValue') { foreach ($n in Nodes "//w:$t") { Fail 'Registry' "unexpected $t`: $($n.OuterXml)" } }
foreach ($k in Nodes '//w:RegistryKey') { if (@(Nodes 'w:RegistryValue' $k).Count -eq 0) { Fail 'Registry' "a key row with no value: $($k.OuterXml)" } }

# ---- properties ----
function PropertyValue([string]$Id) {
    $n = @(Nodes "//w:Property[@Id='$Id']")
    if ($n.Count -eq 0) { return $null }
    $v = Attr $n[0] 'Value'
    if ($null -eq $v -and $n[0].InnerText) { $v = $n[0].InnerText }
    $v
}
$allUsersNodes = @(Nodes "//w:Property[@Id='ALLUSERS']")
if ($allUsersNodes.Count -ne 1 -or (PropertyValue 'ALLUSERS') -cne '1') { Fail 'Property' "ALLUSERS is '$(PropertyValue 'ALLUSERS')' (count=$($allUsersNodes.Count)), expected exactly '1'" }
if (@(Nodes "//w:Property[@Id='MSIINSTALLPERUSER']").Count -gt 0) { Fail 'Property' 'MSIINSTALLPERUSER property must not be defined' }
if ((PropertyValue 'MSIRESTARTMANAGERCONTROL') -cne 'Disable') { Fail 'Property' 'MSIRESTARTMANAGERCONTROL is not Disable' }
if ((PropertyValue 'REBOOT') -cne 'ReallySuppress') { Fail 'Property' 'REBOOT is not ReallySuppress' }
if ((PropertyValue 'ARPSYSTEMCOMPONENT') -cne '1') { Fail 'Property' 'ARPSYSTEMCOMPONENT is not 1' }
foreach ($p in 'KEEPSETTINGS', 'KEEPMEMORY') { $v = PropertyValue $p; if ($v) { Fail 'Property' "$p has a value ($v): it must stay undefined unless given" } }
if ((PropertyValue 'WIXUI_EXITDIALOGOPTIONALTEXT') -cne $finishText) { Fail 'Property' "WIXUI_EXITDIALOGOPTIONALTEXT is not the exit page's sentence" }
$secure = [Collections.Generic.HashSet[string]]::new()
foreach ($n in Nodes '//w:Property[@Secure="yes"]') { $null = $secure.Add((Attr $n 'Id')) }
$scp = PropertyValue 'SecureCustomProperties'
if ($scp) { foreach ($s in $scp -split ';') { if ($s) { $null = $secure.Add($s) } } }
$upgradeProps = @(Nodes '//w:UpgradeVersion' | ForEach-Object { Attr $_ 'Property' } | Where-Object { $_ })
$forbiddenSecure = @('ALLUSERS', 'MSIINSTALLPERUSER', 'ProgramMenuFolder', 'InstallDir')
# MajorUpgrade's two action properties; the first CI run's decompiled source showed them as secure properties and no UpgradeVersion element
$allowedSecure = @(@('KEEPSETTINGS', 'KEEPMEMORY', 'WIX_UPGRADE_DETECTED', 'WIX_DOWNGRADE_DETECTED') + $upgradeProps | Where-Object { $forbiddenSecure -cnotcontains $_ })
Write-Host "Secure: $(@($secure) -join ';')  (upgrade properties: $($upgradeProps -join ';'))"
foreach ($s in $secure) {
    if ($forbiddenSecure -ccontains $s -or $allowedSecure -cnotcontains $s) {
        Fail 'Property' "$s is secure (only the two KEEP properties and the upgrade properties may be)"
    }
}
foreach ($s in 'KEEPSETTINGS', 'KEEPMEMORY') { if (-not $secure.Contains($s)) { Fail 'Property' "$s is not secure" } }

# ---- launch condition: strict per-machine install (blocks ALLUSERS="" / ALLUSERS=2 / MSIINSTALLPERUSER=1) ----
$lc = @(Nodes '/w:Wix/w:Product/w:Condition' | Where-Object { $_.InnerText.Trim() -ceq 'Installed OR (ALLUSERS="1" AND MSIINSTALLPERUSER<>1)' })
if ($lc.Count -ne 1) { Fail 'LaunchCondition' "no launch condition 'Installed OR (ALLUSERS=`"1`" AND MSIINSTALLPERUSER<>1)'" }

Write-Host ''
if ($script:failures.Count -gt 0) {
    Write-Host "check-msi: $($script:failures.Count) failure(s) in $Msi"
    exit 1
}
Write-Host "check-msi: $Msi matches the contract"
