<#
.SYNOPSIS
    RefClip All-in-One Windows Installer (Rust Native Host + Studio Gallery + Chrome/Edge Native Messaging).
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -CollectionRoot "D:\RefClip\collection" -OriginalsRoot "D:\RefClip\originals"
#>
param(
    [string]$CollectionRoot = "",
    [string]$OriginalsRoot = "",
    [switch]$Rebuild,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$BinDir = Join-Path $Root "bin"
New-Item -ItemType Directory -Force $BinDir | Out-Null

$HostExe = Join-Path $BinDir "refclip-host.exe"
$GalleryExe = Join-Path $BinDir "refgallery.exe"
$ServeExe = Join-Path $BinDir "refserve.exe"
$ManifestPath = Join-Path $BinDir "com.refclip.host.json"
$ConfigPath = Join-Path $BinDir "refclip.config.json"

# 1. Build Rust binaries (refclip-host, refgallery, refserve) if missing or -Rebuild specified
if (-not $SkipBuild -and ($Rebuild -or -not (Test-Path $HostExe) -or -not (Test-Path $GalleryExe) -or -not (Test-Path $ServeExe))) {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo -and (Test-Path "$env:USERPROFILE\.cargo\bin\cargo.exe")) {
        $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "Rust toolchain (cargo) not found. Install from https://rustup.rs and re-run install.ps1."
    }

    Write-Host "[1/4] Building Studio Gallery (refgallery + refserve)..."
    Push-Location (Join-Path $Root "gallery")
    try {
        cargo build --release --bin refgallery --bin refserve
        if ($LASTEXITCODE -ne 0) { throw "gallery build failed" }
        Copy-Item "target\release\refgallery.exe" $GalleryExe -Force
        Copy-Item "target\release\refserve.exe" $ServeExe -Force
    } finally { Pop-Location }

    Write-Host "[2/4] Building RefClip Native Host (refclip-host)..."
    Push-Location (Join-Path $Root "native")
    try {
        cargo build --release -j 1
        if ($LASTEXITCODE -ne 0) { throw "native host build failed" }
        Copy-Item "target\release\refclip-host.exe" $HostExe -Force
    } finally { Pop-Location }
}

foreach ($exe in @($HostExe, $GalleryExe, $ServeExe)) {
    if (-not (Test-Path $exe)) {
        throw "Required executable not found: $exe (run install.ps1 without -SkipBuild)"
    }
}

# 2. Initialize or merge local refclip.config.json.
#    기존 파일이 있으면 다른 필드는 그대로 두고, 명시적으로 넘긴 인자만 덮어쓴다.
$defaultBase = Join-Path $env:USERPROFILE "RefClip"
$col = if ($CollectionRoot) { $CollectionRoot } else { Join-Path $defaultBase "collection" }
$orig = if ($OriginalsRoot) { $OriginalsRoot } else { Join-Path $defaultBase "originals" }

$cfgObj = [ordered]@{
    collection_root     = $col
    originals_root      = $orig
    refgallery_bin      = $GalleryExe
    refserve_bin        = $ServeExe
    default_x_section   = "22_X(미분류)"
    default_pin_section = "23_핀터레스트(미분류)"
    serve_port          = 5191
}

function Get-MaxJsonDepth {
    param($Value, [int]$Depth = 0)
    if ($Depth -gt 105) { return $Depth }
    if ($Value -is [System.Collections.IDictionary]) {
        $max = $Depth
        foreach ($v in $Value.Values) {
            $d = Get-MaxJsonDepth -Value $v -Depth ($Depth + 1)
            if ($d -gt $max) { $max = $d }
        }
        return $max
    }
    if ($Value -is [System.Management.Automation.PSCustomObject]) {
        $max = $Depth
        foreach ($p in $Value.PSObject.Properties) {
            if ($null -ne $p) {
                $d = Get-MaxJsonDepth -Value $p.Value -Depth ($Depth + 1)
                if ($d -gt $max) { $max = $d }
            }
        }
        return $max
    }
    if ($Value -is [System.Collections.IEnumerable] -and -not ($Value -is [string])) {
        $max = $Depth
        foreach ($item in $Value) {
            $d = Get-MaxJsonDepth -Value $item -Depth ($Depth + 1)
            if ($d -gt $max) { $max = $d }
        }
        return $max
    }
    return $Depth
}

function ConvertTo-CanonicalJsonNumber {
    param([Parameter(Mandatory = $true)][string]$Token)

    $t = $Token.Trim()
    if ($t -notmatch '^([+-])?(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$') {
        throw "유효한 JSON 숫자 토큰이 아닙니다: $Token"
    }
    $sign = if ($Matches[1] -eq '-') { '-' } else { '' }
    $intPart = $Matches[2]
    $fracPart = if ($null -ne $Matches[3]) { $Matches[3] } else { '' }
    $exp = if ($null -ne $Matches[4] -and $Matches[4] -ne '') { [int]$Matches[4] } else { 0 }

    $digits = ($intPart + $fracPart).TrimStart('0')
    if ($digits.Length -eq 0) {
        return '0'
    }
    $exp10 = $exp - $fracPart.Length
    $trimmedRight = $digits.TrimEnd('0')
    $exp10 += ($digits.Length - $trimmedRight.Length)
    return "$sign$trimmedRight`e$exp10"
}

function Assert-RawJsonNumberFidelity {
    param([Parameter(Mandatory = $true)][string]$RawJson)

    $i = 0
    $len = $RawJson.Length
    $objStack = New-Object 'System.Collections.Generic.Stack[object]'
    $expectKeyStack = New-Object 'System.Collections.Generic.Stack[bool]'

    $readString = {
        param([ref]$idx)
        $sb = New-Object System.Text.StringBuilder
        $p = $idx.Value + 1
        while ($p -lt $len) {
            $sc = $RawJson[$p]
            if ($sc -eq '\') {
                if ($p + 1 -ge $len) {
                    throw "JSON 문자열 이스케이프가 끝나지 않았습니다"
                }
                $esc = $RawJson[$p + 1]
                switch ($esc) {
                    '"'  { [void]$sb.Append('"'); $p += 2 }
                    '\'  { [void]$sb.Append('\'); $p += 2 }
                    '/'  { [void]$sb.Append('/'); $p += 2 }
                    'b'  { [void]$sb.Append([char]8); $p += 2 }
                    'f'  { [void]$sb.Append([char]12); $p += 2 }
                    'n'  { [void]$sb.Append("`n"); $p += 2 }
                    'r'  { [void]$sb.Append("`r"); $p += 2 }
                    't'  { [void]$sb.Append("`t"); $p += 2 }
                    'u'  {
                        if ($p + 5 -ge $len) { throw "JSON \u 이스케이프 길이 부족" }
                        $hex = $RawJson.Substring($p + 2, 4)
                        [void]$sb.Append([char][Convert]::ToInt32($hex, 16))
                        $p += 6
                    }
                    default { [void]$sb.Append($esc); $p += 2 }
                }
                continue
            }
            if ($sc -eq '"') {
                $idx.Value = $p + 1
                return $sb.ToString()
            }
            [void]$sb.Append($sc)
            $p++
        }
        throw "닫히지 않은 JSON 문자열입니다"
    }

    $contextStack = New-Object 'System.Collections.Generic.Stack[string]'
    while ($i -lt $len) {
        $ch = $RawJson[$i]
        if ([char]::IsWhiteSpace($ch)) {
            $i++
            continue
        }
        if ($ch -eq '{') {
            $set = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
            $objStack.Push($set)
            $expectKeyStack.Push($true)
            $contextStack.Push('{')
            $i++
            continue
        }
        if ($ch -eq '}') {
            if ($contextStack.Count -gt 0 -and $contextStack.Peek() -eq '{') {
                [void]$contextStack.Pop()
                [void]$objStack.Pop()
                [void]$expectKeyStack.Pop()
            }
            $i++
            continue
        }
        if ($ch -eq '[') {
            $contextStack.Push('[')
            $i++
            continue
        }
        if ($ch -eq ']') {
            if ($contextStack.Count -gt 0 -and $contextStack.Peek() -eq '[') {
                [void]$contextStack.Pop()
            }
            $i++
            continue
        }
        if ($ch -eq ':') {
            if ($contextStack.Count -gt 0 -and $contextStack.Peek() -eq '{' -and $expectKeyStack.Count -gt 0) {
                [void]$expectKeyStack.Pop()
                $expectKeyStack.Push($false)
            }
            $i++
            continue
        }
        if ($ch -eq ',') {
            if ($contextStack.Count -gt 0 -and $contextStack.Peek() -eq '{' -and $expectKeyStack.Count -gt 0) {
                [void]$expectKeyStack.Pop()
                $expectKeyStack.Push($true)
            }
            $i++
            continue
        }
        if ($ch -eq '"') {
            $refI = [ref]$i
            $strVal = & $readString $refI
            if ($contextStack.Count -gt 0 -and $contextStack.Peek() -eq '{' -and $expectKeyStack.Count -gt 0 -and $expectKeyStack.Peek()) {
                $curSet = $objStack.Peek()
                if (-not $curSet.Add($strVal)) {
                    throw "JSON 객체에 중복 키('$strVal')가 존재해 손실 우려로 중단합니다"
                }
            }
            continue
        }
        if ($ch -eq '-' -or [char]::IsDigit($ch)) {
            $slice = $RawJson.Substring($i)
            if ($slice -match '^(-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?)') {
                $tok = $Matches[1]
                $i += $tok.Length
                $probe = "{`"n`":$tok}" | ConvertFrom-Json
                if ($null -eq $probe -or $null -eq $probe.n) {
                    throw "JSON 숫자($tok) 파싱 결과가 비어 있어 정밀도 손실을 막기 위해 중단합니다"
                }
                $rtJson = (@{ n = $probe.n } | ConvertTo-Json -Compress)
                if ($rtJson -notmatch '^\{"n":([^\}]+)\}$') {
                    throw "JSON 숫자($tok) 왕복 직렬화 검증에 실패했습니다: $rtJson"
                }
                $rtTok = $Matches[1]
                if ((ConvertTo-CanonicalJsonNumber -Token $tok) -cne (ConvertTo-CanonicalJsonNumber -Token $rtTok)) {
                    throw "JSON 숫자($tok)가 PowerShell 변환 중 정밀도 손실($rtTok)이 발생해 덮어쓰기를 중단합니다"
                }
                continue
            }
        }
        $i++
    }
}

function Get-JsonKind {
    param($Val)
    if ($null -eq $Val) { return 'null' }
    if ($Val -is [bool]) { return 'bool' }
    if ($Val -is [string]) { return 'string' }
    if ($Val -is [byte] -or $Val -is [sbyte] -or $Val -is [int16] -or $Val -is [uint16] -or $Val -is [int32] -or $Val -is [uint32] -or $Val -is [int64] -or $Val -is [uint64] -or $Val -is [single] -or $Val -is [double] -or $Val -is [decimal]) {
        return 'number'
    }
    if ($Val -is [System.Collections.IDictionary] -or $Val -is [System.Management.Automation.PSCustomObject]) {
        return 'object'
    }
    if ($Val -is [System.Collections.IList] -or ($Val -is [System.Collections.IEnumerable])) {
        return 'array'
    }
    return 'unknown'
}

function Assert-JsonTreeEqual {
    param(
        $Expected,
        $Actual,
        [string]$Path = '$'
    )

    $expKind = Get-JsonKind -Val $Expected
    $actKind = Get-JsonKind -Val $Actual
    if ($expKind -cne $actKind) {
        throw "JSON 왕복 타입 불일치($Path): 예상=$expKind, 실제=$actKind"
    }

    switch ($expKind) {
        'null' { return }
        'bool' {
            if ($Expected -ne $Actual) {
                throw "JSON 왕복 불일치($Path): bool($Expected != $Actual)"
            }
            return
        }
        'number' {
            $expTok = [Convert]::ToString($Expected, [System.Globalization.CultureInfo]::InvariantCulture)
            $actTok = [Convert]::ToString($Actual, [System.Globalization.CultureInfo]::InvariantCulture)
            if ((ConvertTo-CanonicalJsonNumber -Token $expTok) -cne (ConvertTo-CanonicalJsonNumber -Token $actTok)) {
                throw "JSON 왕복 불일치($Path): 숫자($expTok != $actTok)"
            }
            return
        }
        'string' {
            if ($Expected -cne $Actual) {
                throw "JSON 왕복 불일치($Path): 문자열('$Expected' != '$Actual')"
            }
            return
        }
        'array' {
            $expArr = @($Expected)
            $actArr = @($Actual)
            if ($expArr.Count -ne $actArr.Count) {
                throw "JSON 왕복 불일치($Path): 배열 길이($($expArr.Count) != $($actArr.Count))"
            }
            for ($idx = 0; $idx -lt $expArr.Count; $idx++) {
                Assert-JsonTreeEqual -Expected $expArr[$idx] -Actual $actArr[$idx] -Path "$Path[$idx]"
            }
            return
        }
        'object' {
            $expMap = New-Object 'System.Collections.Generic.Dictionary[string, object]' ([System.StringComparer]::Ordinal)
            if ($Expected -is [System.Collections.IDictionary]) {
                foreach ($k in $Expected.Keys) {
                    $ks = [string]$k
                    if ($expMap.ContainsKey($ks)) {
                        throw "JSON 왕복 불일치($Path): 예상 객체에 중복 키 '$ks'"
                    }
                    $expMap.Add($ks, $Expected[$k])
                }
            } else {
                foreach ($p in $Expected.PSObject.Properties) {
                    if ($expMap.ContainsKey($p.Name)) {
                        throw "JSON 왕복 불일치($Path): 예상 객체에 중복 키 '$($p.Name)'"
                    }
                    $expMap.Add($p.Name, $p.Value)
                }
            }

            $actMap = New-Object 'System.Collections.Generic.Dictionary[string, object]' ([System.StringComparer]::Ordinal)
            if ($Actual -is [System.Collections.IDictionary]) {
                foreach ($k in $Actual.Keys) {
                    $ks = [string]$k
                    if ($actMap.ContainsKey($ks)) {
                        throw "JSON 왕복 불일치($Path): 실제 객체에 중복 키 '$ks'"
                    }
                    $actMap.Add($ks, $Actual[$k])
                }
            } else {
                foreach ($p in $Actual.PSObject.Properties) {
                    if ($actMap.ContainsKey($p.Name)) {
                        throw "JSON 왕복 불일치($Path): 실제 객체에 중복 키 '$($p.Name)'"
                    }
                    $actMap.Add($p.Name, $p.Value)
                }
            }

            if ($expMap.Count -ne $actMap.Count) {
                throw "JSON 왕복 불일치($Path): 키 개수($($expMap.Count) != $($actMap.Count))"
            }
            foreach ($kv in $expMap.GetEnumerator()) {
                $actVal = $null
                if (-not $actMap.TryGetValue($kv.Key, [ref]$actVal)) {
                    throw "JSON 왕복 불일치($Path): 키 '$($kv.Key)' 누락(대소문자 정확 일치 필요)"
                }
                Assert-JsonTreeEqual -Expected $kv.Value -Actual $actVal -Path "$Path.$($kv.Key)"
            }
            return
        }
        default {
            throw "JSON 왕복 불일치($Path): 지원하지 않는 타입($expKind)"
        }
    }
}

$mergedObj = New-Object 'System.Collections.Specialized.OrderedDictionary' ([System.StringComparer]::Ordinal)
if (Test-Path $ConfigPath) {
    try {
        $rawCfg = Get-Content -Path $ConfigPath -Raw -Encoding UTF8
        if ([string]::IsNullOrWhiteSpace($rawCfg)) {
            throw "기존 설정 파일이 비어 있습니다"
        }
        Assert-RawJsonNumberFidelity -RawJson $rawCfg
        $old = $rawCfg | ConvertFrom-Json
        if (-not ($old -is [System.Management.Automation.PSCustomObject])) {
            throw "기존 설정 파일의 최상위 JSON이 객체가 아닙니다"
        }
        # P2-05: 기존 파일의 모든 추가·사용자 정의 필드를 그대로 보존한 뒤,
        # 비어 있는 기본값과 이번 설치 인자만 덧씌운다.
        foreach ($prop in $old.PSObject.Properties) {
            if ($null -ne $prop -and $prop.Name) {
                $mergedObj[$prop.Name] = $prop.Value
            }
        }
    } catch {
        throw "기존 $ConfigPath 파일을 해석할 수 없어 덮어쓰기를 중단했습니다: $($_.Exception.Message)"
    }
}

foreach ($name in @($cfgObj.Keys)) {
    if (-not $mergedObj.Contains($name) -or $null -eq $mergedObj[$name] -or "$($mergedObj[$name])" -eq "") {
        $mergedObj[$name] = $cfgObj[$name]
    }
}
if ($CollectionRoot) { $mergedObj["collection_root"] = $CollectionRoot }
if ($OriginalsRoot) { $mergedObj["originals_root"] = $OriginalsRoot }
$mergedObj["refgallery_bin"] = $GalleryExe
$mergedObj["refserve_bin"] = $ServeExe
$cfgObj = $mergedObj

$cfgDepth = Get-MaxJsonDepth -Value $cfgObj
if ($cfgDepth -ge 100) {
    throw "설정 JSON 중첩 깊이($cfgDepth)가 ConvertTo-Json 상한(100)을 넘어 손실 우려로 쓰기를 중단합니다"
}

$col = [string]$cfgObj["collection_root"]
$orig = [string]$cfgObj["originals_root"]
New-Item -ItemType Directory -Force (Join-Path $col "22_X(미분류)") | Out-Null
New-Item -ItemType Directory -Force (Join-Path $col "23_핀터레스트(미분류)") | Out-Null
New-Item -ItemType Directory -Force $orig | Out-Null

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$serializedCfg = $cfgObj | ConvertTo-Json -Depth 100
Assert-RawJsonNumberFidelity -RawJson $serializedCfg
$roundtripCfg = $serializedCfg | ConvertFrom-Json
Assert-JsonTreeEqual -Expected $cfgObj -Actual $roundtripCfg -Path '$'
[IO.File]::WriteAllText($ConfigPath, $serializedCfg + "`n", $utf8NoBom)
Write-Host "[3/4] Wrote local config: $ConfigPath"

# 3. Generate Native Messaging manifest pointing to exact installed binary path
$nmManifest = [ordered]@{
    name            = "com.refclip.host"
    description     = "RefClip Rust Native Messaging Host (X & Pinterest Reference Collector)"
    path            = $HostExe
    type            = "stdio"
    allowed_origins = @("chrome-extension://daldnechcmdcfdblgjdifhpiiepofeaa/")
}
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText($ManifestPath, ($nmManifest | ConvertTo-Json -Depth 4) + "`n", $utf8NoBom)

# 4. Register Native Messaging Host for Chrome & Edge (HKCU — no admin required)
$RegPaths = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.refclip.host",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.refclip.host"
)
foreach ($RegPath in $RegPaths) {
    New-Item -Path $RegPath -Force | Out-Null
    Set-ItemProperty -Path $RegPath -Name "(default)" -Value $ManifestPath
    Write-Host "Registered: $RegPath -> $ManifestPath"
}

Write-Host ""
Write-Host "[4/4] Running Host Self-Check..."
& $HostExe --check
if ($LASTEXITCODE -ne 0) {
    throw "refclip-host.exe --check failed with exit code $LASTEXITCODE"
}

Write-Host ""
Write-Host "Next Step — Load the Chrome / Edge Extension:"
Write-Host "  1. Open chrome://extensions (or edge://extensions)"
Write-Host "  2. Enable 'Developer mode' (top-right)"
Write-Host "  3. Click 'Load unpacked' -> select: $(Join-Path $Root 'extension')"
Write-Host "  4. Fixed Extension ID (daldnechcmdcfdblgjdifhpiiepofeaa) connects automatically!"
