# RefClip Native Messaging Host 레지스트리 제거 스크립트
$ErrorActionPreference = "Stop"

$RegPaths = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.refclip.host",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.refclip.host"
)

foreach ($RegPath in $RegPaths) {
    if (Test-Path $RegPath) {
        Remove-Item -Path $RegPath -Recurse -Force
        Write-Host "제거 완료: $RegPath"
    }
}
