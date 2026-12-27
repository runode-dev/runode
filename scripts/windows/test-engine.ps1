# Takes the built-in Docker engine through its life on a Windows machine with WSL 2: turned on, used by docker, compose
# and kubectl, stopped, woken up, turned off and deleted. For a throwaway machine only: it hides the docker and kubectl
# that are installed and works in the account's own folders.
param(
    # The folder with runode.exe and rn.exe, a debug build.
    [Parameter(Mandatory = $true)]
    [string]$Bin
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$env:WSL_UTF8 = '1'

$Bin = (Resolve-Path $Bin).Path
$context = 'runode-dev'
$domain = 'runode.local'
$data = Join-Path $HOME '.runode'
$engine = Join-Path $data 'engine-dev'
$plugins = Join-Path $HOME '.docker\cli-plugins'
$rn = Join-Path $Bin 'rn.exe'
$work = Join-Path $HOME 'runode 测试'
$failed = [Collections.Generic.List[string]]::new()

function Check([string]$What, [scriptblock]$Do) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $result = 'PASS'
    try { & $Do } catch {
        $result = 'FAIL'
        $failed.Add($What)
        Write-Host "::error::${What}: $_"
    }
    Write-Host ('{0} {1,6:n1}s  {2}' -f $result, $clock.Elapsed.TotalSeconds, $What)
}

# Runs a program and returns what it prints.
function Run {
    $program, $rest = $args[0], @($args | Select-Object -Skip 1)
    $said = & $program @rest 2>&1
    if ($LASTEXITCODE -ne 0) { throw "$program $rest exited with ${LASTEXITCODE}: $(($said | Out-String).Trim())" }
    # What docker says about its progress goes to the standard error.
    ($said | Where-Object { $_ -isnot [Management.Automation.ErrorRecord] } | Out-String).Trim()
}

function Same($Got, $Want) {
    if ("$Got" -ne "$Want") { throw "got '$Got', want '$Want'" }
}

function Until([int]$Seconds, [string]$What, [scriptblock]$Do) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    $last = $null
    while ((Get-Date) -lt $deadline) {
        try { if (& $Do) { return } } catch { $last = $_ }
        Start-Sleep -Seconds 1
    }
    throw "no $What after $Seconds seconds. $last"
}

function Status { Run $rn engine status --json | ConvertFrom-Json }
function Docker { Run $docker --context $context @args }
function Kubectl { Run $kubectl --context $context @args }
function Web([int]$Port) { (Invoke-WebRequest "http://localhost:$Port" -TimeoutSec 5).Content.Trim() }
function Answers([int]$Port) { try { Web $Port | Out-Null; $true } catch { $false } }
function Page([string]$Url) { (Invoke-WebRequest $Url -TimeoutSec 5).Content.Trim() }
# What the setup of the local domains leaves on the machine: the certificate, and the rule that looks the names up.
function Trusted {
    Get-ChildItem Cert:\CurrentUser\Root, Cert:\LocalMachine\Root | Where-Object Subject -Like "*($domain)*"
}
function NameRules { Get-DnsClientNrptRule | Where-Object Namespace -Contains ".$domain" }
# The settings of docker and kubectl that name the engine.
function Links {
    Get-ChildItem "$HOME\.docker", "$HOME\.kube" -Recurse -File -Include config, *.json -ErrorAction Ignore |
        Select-String -SimpleMatch $context -List | ForEach-Object Path
}
# The WSL distributions there are. WSL can hang, so it is not waited for without end.
function Distros([string]$Which) {
    $out = New-TemporaryFile
    $wsl = Start-Process wsl.exe -ArgumentList '--list', '--quiet', $Which -NoNewWindow -PassThru -RedirectStandardOutput $out
    # The exit code is lost unless the handle was read while the process ran.
    $null = $wsl.Handle
    if (-not $wsl.WaitForExit(30000)) { $wsl.Kill(); throw 'WSL does not answer' }
    if ($wsl.ExitCode -ne 0) { throw "wsl.exe --list $Which exited with $($wsl.ExitCode)" }
    (Get-Content -Raw $out) -split '\s+'
}
function EngineProcess { Get-CimInstance Win32_Process -Filter "Name='runode.exe'" | Where-Object CommandLine -Match '--engine' }

function Start-RunodeHost {
    $process = Start-Process (Join-Path $Bin 'runode.exe') -ArgumentList '--host', '--stay' -PassThru
    Until 30 'host' { Run $rn list; $true }
    $process
}

if ((Test-Path $engine) -or (Distros '--all') -contains $context) {
    throw 'this machine has the engine of a debug build already, and the images and volumes in it would be deleted'
}
if (-not (Get-Service docker -ErrorAction Ignore)) { throw 'the second half needs a docker service of another engine' }

New-Item -ItemType Directory -Force $work, (Join-Path $data 'run') | Out-Null
$layout = @{ index = 1; front = $true; workspaces = @(@{ index = 1; dir = $HOME; active = $true; tabs = @() }) }
ConvertTo-Json $layout -Depth 9 -AsArray | Set-Content (Join-Path $data 'run\host-layout-dev.json')

Write-Host '--- Nothing installed'
Stop-Service docker -Force
$hidden = @(Get-Command docker, kubectl -All -CommandType Application -ErrorAction Ignore | ForEach-Object Source)
$hidden += @("$env:ProgramData\Docker\cli-plugins", "$env:ProgramFiles\Docker\cli-plugins", $plugins) |
    Where-Object { Test-Path $_ }
$hidden = $hidden | Select-Object -Unique
$hidden | ForEach-Object { Rename-Item -LiteralPath $_ "$(Split-Path -Leaf $_).hidden"; Write-Host "hid $_" }
$docker = Join-Path $engine 'bin\docker.exe'
$kubectl = Join-Path $engine 'bin\kubectl.exe'
$hostProcess = Start-RunodeHost

Check 'nothing runs until it is enabled' {
    Same (Status).enabled $false
    if (EngineProcess) { throw 'an engine process runs' }
    if ((Distros '--all') -contains $context) { throw 'the distribution is there' }
}
Check 'enable' {
    Run $rn engine enable | Write-Host
    $status = Status
    Same $status.status.phase 'on'
    Same $status.status.docker_unlinked ''
    if ((Distros '--running') -notcontains $context) { throw 'the distribution does not run' }
    Write-Host ($status | ConvertTo-Json -Depth 5 -Compress)
}
Check 'docker uses it by default, as there is no other engine' { Same (Run $docker context show) $context }
Check 'run a container' { if ((Docker run --rm hello-world) -notmatch 'Hello from Docker') { throw 'no greeting' } }
Check 'a published port opens on localhost' {
    Docker run -d --name web -p 8080:80 nginx:alpine | Out-Null
    Until 20 'page' { (Web 8080) -match 'nginx' }
    Same (Status).status.containers 1
}
Check 'a mounted folder is the same inside and outside' {
    [IO.File]::WriteAllText((Join-Path $work 'outside.txt'), 'from Windows')
    Same (Docker run --rm -v "${work}:/work" alpine sh -c 'cat /work/outside.txt; echo inside > /work/inside.txt') 'from Windows'
    Same (Get-Content (Join-Path $work 'inside.txt')) 'inside'
    Same (Docker run --rm --mount "type=bind,source=$work,target=/work" alpine cat /work/inside.txt) 'inside'
}
Check 'compose builds an image and mounts a relative path' {
    Set-Content (Join-Path $work 'Dockerfile') "FROM nginx:alpine`nRUN echo built > /usr/share/nginx/html/index.html"
    Set-Content (Join-Path $work 'compose.yaml') @'
name: shop
services:
  web:
    build: .
    image: local/web:1
    ports: ["8081:80"]
    volumes: ["./outside.txt:/usr/share/nginx/html/outside.txt:ro"]
'@
    Docker compose -f (Join-Path $work 'compose.yaml') up -d --build | Out-Null
    Until 20 'page' { (Web 8081) -eq 'built' }
    Same (Invoke-RestMethod 'http://localhost:8081/outside.txt') 'from Windows'
    Docker compose -f (Join-Path $work 'compose.yaml') down | Out-Null
}
Check 'local domains are set up' {
    Same (Status).domains_set_up $false
    # Trusting a certificate for one account asks on the screen, and nobody is there to answer. For the whole machine an
    # administrator can do it without a question, and then the engine finds it trusted. It made the certificate when it
    # was asked for its status.
    $certificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new((Join-Path $engine 'domains\root.der'))
    $store = [Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
    $store.Open('ReadWrite')
    try { $store.Add($certificate) } finally { $store.Close() }
    Run $rn engine domains | Write-Host
    Same (Status).domains_set_up $true
    Same @(NameRules).Count 1
}
# The machine comes with IIS, which holds port 80.
Check 'a taken port 80 is reported and opens once it is free' {
    Start-Service W3SVC
    Docker run -d --name plain nginx:alpine | Out-Null
    Until 20 'report of port 80' { (Status).status.refused | Where-Object { $_.port -eq 80 -and $_.domains -and -not $_.reason } }
    Stop-Service W3SVC -Force
    Until 20 'end of the report' { -not (Status).status.refused }
}
Check 'a container opens by name over http and https without a published port' {
    Until 20 'page' { (Page "http://plain.$domain") -match 'nginx' }
    Until 20 'page over https' { (Page "https://plain.$domain") -match 'nginx' }
}
Check 'the name goes with the container' {
    Docker stop plain | Out-Null
    Until 20 'end of the name' { (Status).status.sites.domain -notcontains "plain.$domain" }
    Until 20 'end of the page' { try { Page "http://plain.$domain" | Out-Null; $false } catch { $true } }
    Docker rm plain | Out-Null
}
Check 'compose services open by name, also on a published port' {
    Set-Content (Join-Path $work 'names.yaml') @'
name: names
services:
  web:
    image: local/web:1
  db:
    image: redis:alpine
    ports: ["6379:6379"]
'@
    Docker compose -f (Join-Path $work 'names.yaml') up -d | Out-Null
    Until 20 'page' { (Page "http://web.names.$domain") -eq 'built' }
    Until 20 'answer of the database' {
        $client = [Net.Sockets.TcpClient]::new("db.names.$domain", 6379)
        try {
            $stream = $client.GetStream()
            $stream.ReadTimeout = 5000
            $stream.Write([Text.Encoding]::ASCII.GetBytes("PING`r`n"))
            [IO.StreamReader]::new($stream).ReadLine() -eq '+PONG'
        } finally { $client.Dispose() }
    }
    Docker compose -f (Join-Path $work 'names.yaml') down | Out-Null
}
Check 'a terminal of Runode finds docker' {
    $session = Run $rn open
    Run $rn wait $session --for quiet 2 --timeout 30 | Out-Null
    Run $rn send $session 'docker ps --format "name={{.Names}}"' --enter | Out-Null
    try { Until 20 'container in the terminal' { (Run $rn read $session) -match 'name=web' } }
    catch { Write-Host (Run $rn read $session); throw }
    finally { Run $rn kill $session | Out-Null }
}
Check 'k3s runs an image that was built here' {
    Run $rn engine k3s on | Write-Host
    Same (Status).status.kubectl_unlinked ''
    Until 60 'ready node' { (Kubectl get nodes) -match ' Ready ' }
    Kubectl create deployment shop --image=local/web:1 --port=80 | Out-Null
    Kubectl create service nodeport shop --tcp=80:80 --node-port=30080 | Out-Null
    Kubectl rollout status deployment/shop --timeout=120s | Out-Null
    Until 30 'page' { (Web 30080) -eq 'built' }
}
Check 'stop' {
    Docker run --rm -v kept:/data alpine sh -c 'echo kept > /data/file' | Out-Null
    Run $rn engine stop | Out-Null
    Same (Status).status.phase 'off'
    if ((Distros '--running') -contains $context) { throw 'the distribution still runs' }
}
Check 'docker wakes it up' { Docker ps | Out-Null; Same (Status).status.phase 'on' }
Check 'a volume and the cluster are still there' {
    Same (Docker run --rm -v kept:/data alpine cat /data/file) 'kept'
    Until 120 'page' { (Web 30080) -eq 'built' }
}
Check 'turning k3s off ends the cluster but not the containers' {
    Docker start web | Out-Null
    Until 20 'page' { Answers 8080 }
    Run $rn engine k3s off | Out-Null
    Until 60 'end of the cluster' { -not (Answers 30080) }
    Same (Status).status.kubernetes $false
    if (-not (Answers 8080)) { throw 'the container stopped too' }
}
Check 'disable leaves the data and nothing else' {
    # The current context and the context of docker, and the settings of kubectl.
    Same @(Links).Count 3
    Run $rn engine disable | Out-Null
    Until 30 'end of the engine process' { -not (EngineProcess) }
    Same (Status).enabled $false
    Same (Run $docker context show) 'default'
    if (Links) { throw "still named in $(Links)" }
    Run $rn engine enable | Out-Null
    Same (Docker run --rm -v kept:/data alpine cat /data/file) 'kept'
}
Check 'delete leaves nothing' {
    # This script put it there for the whole machine, so the engine is not the one to take it away.
    Get-ChildItem Cert:\LocalMachine\Root | Where-Object Subject -Like "*($domain)*" | Remove-Item
    Run $rn engine delete --yes | Out-Null
    if ((Distros '--all') -contains $context) { throw 'the distribution is still there' }
    if (Test-Path $engine) { throw "left behind: $(Get-ChildItem -Recurse -Name $engine)" }
    if (Get-ChildItem $plugins -ErrorAction Ignore) { throw "left behind: $(Get-ChildItem -Name $plugins)" }
    if (Links) { throw "still named in $(Links)" }
    if (Trusted) { throw 'the certificate is still trusted' }
    if (NameRules) { throw 'the rule for looking up local domains is still there' }
}

Write-Host '--- With the docker of another engine'
# The engine made this folder anew after it was hidden.
if ($hidden -contains $plugins) { Remove-Item $plugins -Recurse -Force -ErrorAction Ignore }
$hidden | ForEach-Object { Rename-Item -LiteralPath "$_.hidden" (Split-Path -Leaf $_) }
Start-Service docker
$docker = (Get-Command docker -CommandType Application | Select-Object -First 1).Source
New-Item -ItemType Directory -Force $engine | Out-Null
@{ cpus = 2; memory = 4; disk = 64; idle_minutes = 1; kubernetes = $false } | ConvertTo-Json |
    Set-Content (Join-Path $engine 'settings.json')

Check 'the default stays on the other engine' {
    Run $rn engine enable | Out-Null
    Same (Run $docker context show) 'default'
    Same (Docker info --format '{{.OSType}}') 'linux'
    if (Test-Path (Join-Path $engine 'bin\docker.exe')) { throw 'downloaded another docker' }
}
Check 'it stops when idle and wakes up again' {
    Until 180 'stop' { (Status).status.phase -eq 'off' }
    if ((Distros '--running') -contains $context) { throw 'the distribution still runs' }
    Docker run --rm alpine true | Out-Null
}
Check 'its process ends with the host' {
    Run $rn engine stop | Out-Null
    Stop-Process -Id $hostProcess.Id
    Until 240 'end of the engine process' { -not (EngineProcess) }
    $script:hostProcess = Start-RunodeHost
    Until 30 'engine process' { EngineProcess }
    Docker ps | Out-Null
}
Check 'delete' { Run $rn engine delete --yes | Out-Null }
Stop-Process -Id $hostProcess.Id

if ($failed) { throw "$($failed.Count) checks failed: $($failed -join '; ')" }
Write-Host 'All checks passed'
