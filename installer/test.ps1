# Installs, updates and removes Tunplorer for real, and looks for leftovers.
# Needs administrator rights and a PC without Tunplorer.
param([Parameter(Mandatory)][string]$Setup, [string]$Log = $env:TEMP)
$ErrorActionPreference = 'Stop'
$app = "$env:ProgramFiles\Tunplorer"
$service = "$app\tunplorer-service.exe"
$places = @(
    $app
    "$env:ProgramFiles\TunplorerIndex"
    "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\Tunplorer.lnk"
    'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{6D0B1C0E-3C53-4B7E-9B0B-6B0A5C1F7E42}_is1'
    'HKLM:\SYSTEM\CurrentControlSet\Services\TunplorerIndex'
)

function Assert-That([bool]$ok, [string]$what) {
    if (-not $ok) { throw "FAILED: $what" }
    "ok  $what"
}
function Invoke-Setup([string]$program, [string]$name, [string[]]$more = @()) {
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$Log\$name.log`"") + $more
    (Start-Process $program -ArgumentList $arguments -Wait -PassThru).ExitCode
}
function Assert-Search {
    Assert-That ((Get-Service TunplorerIndex).Status -eq 'Running') 'the service runs'
    # A name that nothing else has. Reading the drives takes a while.
    $probe = Join-Path $env:TEMP "tunplorer-probe-$PID.txt"
    Set-Content $probe 'x'
    $until = (Get-Date).AddMinutes(4)
    do {
        Start-Sleep 1
        $found = (& $service search (Split-Path $probe -Leaf) | Out-String) -match [regex]::Escape((Split-Path $probe -Leaf))
    } until ($found -or (Get-Date) -gt $until)
    Remove-Item $probe
    & $service status
    Assert-That $found 'the search finds a new file'
}

foreach ($place in $places) { Assert-That (-not (Test-Path $place)) "not there before: $place" }

Assert-That ((Invoke-Setup $Setup 'install') -eq 0) 'installs'
foreach ($place in $places) { Assert-That (Test-Path $place) "made: $place" }
foreach ($file in 'LICENSE.txt', 'THIRD-PARTY.txt') { Assert-That (Test-Path "$app\$file") "has $file" }
Assert-Search

# Not the settings of whoever runs this.
$env:EXPLORER_DATA = "$Log\tunplorer-test-data"
$program = Start-Process "$app\tunplorer.exe" -PassThru
Start-Sleep 5
Assert-That (-not $program.HasExited) 'Tunplorer starts'
Assert-That ((Invoke-Setup $Setup 'while-running') -ne 0) 'does not update while Tunplorer runs'
Assert-That (-not $program.HasExited) 'and leaves it running'
Stop-Process $program -Force
$program.WaitForExit()

Assert-That ((Invoke-Setup $Setup 'update') -eq 0) 'installs over the old version'
Assert-Search

Assert-That ((Invoke-Setup $Setup 'without-search' @('/TASKS=""')) -eq 0) 'installs without the search'
Assert-That (-not (Get-Service TunplorerIndex -ErrorAction Ignore)) 'which removes the service'
Assert-That ((Invoke-Setup $Setup 'with-search' @('/TASKS="search"')) -eq 0) 'installs the search again'
Assert-That ((Get-Service TunplorerIndex).Status -eq 'Running') 'the service runs'

Assert-That ((Invoke-Setup "$app\unins000.exe" 'uninstall') -eq 0) 'uninstalls'
foreach ($place in $places) { Assert-That (-not (Test-Path $place)) "gone: $place" }
'All fine.'
