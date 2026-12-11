# Phase 7a : construction de viogpu3d (KMD + Neptune + Venus) dans l'invité, signature par un certificat de test généré ici.
$ErrorActionPreference = 'Stop'
$arch = if ($env:FV_ARCH) { $env:FV_ARCH } else { 'arm64' }
$work = 'C:\fvbuild'
New-Item -ItemType Directory -Force $work | Out-Null
$pfx = Join-Path $work 'fv-test-signing.pfx'
$cer = Join-Path $work 'fv-test-signing.cer'
$env:VIOGPU_SIGN_PASSWORD = 'fv-test-only'
if (-not (Test-Path $pfx)) {
    $c = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Ferrovisor Test Signing (phase 7a)' -CertStoreLocation Cert:\LocalMachine\My -NotAfter (Get-Date).AddYears(5) -KeyExportPolicy Exportable
    $sec = ConvertTo-SecureString $env:VIOGPU_SIGN_PASSWORD -AsPlainText -Force
    Export-PfxCertificate -Cert $c -FilePath $pfx -Password $sec | Out-Null
    Export-Certificate -Cert $c -FilePath $cer | Out-Null
    Remove-Item "Cert:\LocalMachine\My\$($c.Thumbprint)"
}
$env:Path = 'C:\Program Files\Git\cmd;C:\Program Files\Python312;C:\Program Files\Python312\Scripts;' + $env:Path
Set-Location C:\fvsrc\build-viogpu3d
@"
@{
    KmdSource = 'C:\fvsrc\viogpu-wddm'
    UmdSource = 'C:\fvsrc\mesa'
}
"@ | Set-Content config.psd1
git config --global --add safe.directory '*'
# Correctif Apple Silicon : blobs et offsets alignés sur la page hôte de 16 Kio (voir docs/phase-7a.md)
powershell -NoProfile -ExecutionPolicy Bypass -File C:\fvbuild\patch-hostpage.ps1
$ErrorActionPreference = 'Continue'
& .\build.ps1 -Target all -Arch $arch -Sign test -CertFile $pfx *>&1 | Tee-Object -FilePath C:\fvbuild\build-$arch.log
"EXIT=$LASTEXITCODE"
