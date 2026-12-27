# Builds the Android app (the window and inocode-server) as target\android\inocode-<abi>.apk.
#
#   build.ps1                      for phones (arm64-v8a)
#   build.ps1 -Abi x86_64          for the emulator
#   build.ps1 -Keystore <file>     signed with that key; its password is in INOCODE_KEYSTORE_PASSWORD
#
# Needs: rustup target add aarch64-linux-android (or x86_64-linux-android), the Android SDK
# (ANDROID_HOME, with build-tools, a platform and an NDK) and a JDK (JAVA_HOME).
# Without -Keystore the APK is signed with the debug key, made in ANDROID_USER_HOME if there is none.
param(
    [ValidateSet('arm64-v8a', 'x86_64')][string]$Abi = 'arm64-v8a',
    [string]$Keystore
)

$ErrorActionPreference = 'Stop'
$minSdk = 26
$targetSdk = 35
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$triple = @{ 'arm64-v8a' = 'aarch64-linux-android'; 'x86_64' = 'x86_64-linux-android' }[$Abi]

function Invoke-Tool([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$(Split-Path $Program -Leaf) failed ($LASTEXITCODE)" }
}
function Get-Newest([string]$Folder) {
    Get-ChildItem $Folder -Directory | Sort-Object { [version](($_.Name -replace '[^0-9.]', '') + '.0') } | Select-Object -Last 1
}

$sdk = $env:ANDROID_HOME
if (-not $sdk) { throw 'ANDROID_HOME is not set' }
if (-not $env:JAVA_HOME) { throw 'JAVA_HOME is not set' }
$tools = (Get-Newest "$sdk\build-tools").FullName
$ndk = if ($env:ANDROID_NDK_ROOT) { $env:ANDROID_NDK_ROOT } else { (Get-Newest "$sdk\ndk").FullName }
$androidJar = "$sdk\platforms\android-$targetSdk\android.jar"
$keytool = "$env:JAVA_HOME\bin\keytool.exe"

# The library
$bin = "$ndk\toolchains\llvm\prebuilt\windows-x86_64\bin"
$name = $triple.Replace('-', '_')
$env:ANDROID_NDK_ROOT = $ndk
$env:ANDROID_NDK = $ndk
$env:ANDROID_PLATFORM = "android-$targetSdk"
Set-Item "env:CARGO_TARGET_$($name.ToUpper())_LINKER" "$bin\$triple$minSdk-clang.cmd"
Set-Item "env:CC_$name" "$bin\$triple$minSdk-clang.cmd"
Set-Item "env:CXX_$name" "$bin\$triple$minSdk-clang++.cmd"
Set-Item "env:AR_$name" "$bin\llvm-ar.exe"
Push-Location $root
try {
    Invoke-Tool cargo @('rustc', '-p', 'inocode-desktop', '--lib', '--crate-type', 'cdylib', '--profile', 'gui', '--target', $triple)
    Invoke-Tool cargo @('build', '-p', 'inocode-server', '--profile', 'gui', '--target', $triple)
    $metadata = Invoke-Tool cargo @('metadata', '--no-deps', '--format-version', '1') | ConvertFrom-Json
} finally {
    Pop-Location
}
$version = ($metadata.packages | Where-Object name -eq 'inocode-desktop').version
$parts = $version.Split('.')
$versionCode = [int]$parts[0] * 10000 + [int]$parts[1] * 100 + [int]$parts[2]
$library = "$($metadata.target_directory)\$triple\gui\libinocode_gui.so"
$server = "$($metadata.target_directory)\$triple\gui\inocode-server"

# The package
$out = "$($metadata.target_directory)\android"
$work = "$out\$Abi"
if (Test-Path $work) { Remove-Item $work -Recurse -Force }
New-Item -ItemType Directory -Force "$work\icon\drawable-nodpi" | Out-Null
Copy-Item "$root\gui\assets\app\icon.png" "$work\icon\drawable-nodpi\icon.png"
Invoke-Tool "$tools\aapt2.exe" @('compile', '--dir', "$PSScriptRoot\res", '-o', "$work\res.zip")
Invoke-Tool "$tools\aapt2.exe" @('compile', '--dir', "$work\icon", '-o', "$work\icon.zip")
Invoke-Tool "$tools\aapt2.exe" @('link', '-o', "$work\unaligned.apk", '-I', $androidJar,
    '--manifest', "$PSScriptRoot\AndroidManifest.xml", '--java', "$work\java",
    '--min-sdk-version', $minSdk, '--target-sdk-version', $targetSdk,
    '--version-code', $versionCode, '--version-name', $version, "$work\res.zip", "$work\icon.zip")
New-Item -ItemType Directory -Force "$work\classes", "$work\dex" | Out-Null
$sources = Get-ChildItem "$PSScriptRoot\java", "$work\java" -Recurse -Filter *.java | ForEach-Object FullName
Invoke-Tool "$env:JAVA_HOME\bin\javac.exe" (@('-nowarn', '-source', '11', '-target', '11', '-encoding', 'UTF-8',
    '-classpath', $androidJar, '-d', "$work\classes") + $sources)
$classes = Get-ChildItem "$work\classes" -Recurse -Filter *.class | ForEach-Object FullName
Invoke-Tool "$tools\d8.bat" (@('--release', '--min-api', $minSdk, '--lib', $androidJar, '--output', "$work\dex") + $classes)
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::Open("$work\unaligned.apk", 'Update')
try {
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $library, "lib/$Abi/libinocode_gui.so", 'Optimal')
    # The system lets an app run programs only from its library folder, where files named like this go.
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $server, "lib/$Abi/libinocode_server.so", 'Optimal')
    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, "$work\dex\classes.dex", 'classes.dex', 'Optimal')
} finally {
    $zip.Dispose()
}
Invoke-Tool "$tools\zipalign.exe" @('-f', '-p', '4', "$work\unaligned.apk", "$work\aligned.apk")

# The signature
$password = 'env:INOCODE_KEYSTORE_PASSWORD'
if ($Keystore) {
    if (-not $env:INOCODE_KEYSTORE_PASSWORD) { throw 'INOCODE_KEYSTORE_PASSWORD is not set' }
} else {
    $home_ = if ($env:ANDROID_USER_HOME) { $env:ANDROID_USER_HOME } else { "$env:USERPROFILE\.android" }
    $Keystore = "$home_\debug.keystore"
    $password = 'pass:android'
    if (-not (Test-Path $Keystore)) {
        New-Item -ItemType Directory -Force $home_ | Out-Null
        Invoke-Tool $keytool @('-genkeypair', '-keystore', $Keystore, '-storepass', 'android', '-keypass', 'android',
            '-alias', 'androiddebugkey', '-keyalg', 'RSA', '-keysize', '2048', '-validity', '10000',
            '-dname', 'CN=Android Debug,O=Android,C=US')
    }
}
$apk = "$out\inocode-$Abi.apk"
Invoke-Tool "$tools\apksigner.bat" @('sign', '--ks', $Keystore, '--ks-pass', $password, '--out', $apk, "$work\aligned.apk")
Invoke-Tool "$tools\apksigner.bat" @('verify', $apk)
'{0}  {1:N1} MB (library {2:N1} MB)' -f $apk, ((Get-Item $apk).Length / 1MB), ((Get-Item $library).Length / 1MB)
