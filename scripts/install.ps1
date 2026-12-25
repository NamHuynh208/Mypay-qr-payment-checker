# irm https://github.com/NamHuynh208/mypay-vietqr-payment-checker/releases/latest/download/install.ps1 | iex
# ASCII only: Windows PowerShell 5.1 misreads accented text piped from irm.
& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  $release = 'https://github.com/NamHuynh208/mypay-vietqr-payment-checker/releases/latest/download'
  $dir = if ($env:MYPAY_DIR) { $env:MYPAY_DIR } else { Join-Path $env:USERPROFILE 'mypay' }
  $program = Join-Path $dir 'mypay.exe'
  $newProgram = Join-Path $dir '.mypay-download.exe'
  $compose = Join-Path $dir 'docker-compose.yml'
  $newCompose = Join-Path $dir '.docker-compose.yml.new'
  $paymentsFile = Join-Path $dir '.payments.json.tmp'

  # throw, never exit: exit would close the user's terminal when run through iex
  try {
    if ((Test-Path (Join-Path $dir 'Cargo.toml')) -or (Test-Path (Join-Path $dir 'package.json'))) {
      throw "$dir contains source code. Set `$env:MYPAY_DIR to another folder and run this command again."
    }

    # An update keeps the version that is already installed.
    $mode = $env:MYPAY_MODE
    if (-not $mode) {
      if (Test-Path $compose) { $mode = 'docker' }
      elseif (Test-Path $program) { $mode = 'app' }
      else {
        Write-Host "Both versions start with this computer and again if they stop.`n"
        Write-Host '  1) App     light, no Docker needed (MB Bank, ACB and Techcombank use your Chrome or Edge)'
        Write-Host "  2) Docker  separate from the rest of the computer, brings its own browser`n"
        $mode = if ((Read-Host 'Which one? [1]').Trim() -eq '2') { 'docker' } else { 'app' }
      }
    }
    if ($mode -notin 'app', 'docker') { throw 'MYPAY_MODE must be app or docker.' }

    if ($mode -eq 'app') {
      New-Item -ItemType Directory -Force $dir | Out-Null
      Write-Host 'Downloading Mypay...'
      Invoke-WebRequest "$release/mypay-win32-x64.exe" -OutFile $newProgram -UseBasicParsing
      $oldDir = $env:MYPAY_DIR
      $env:MYPAY_DIR = $dir
      try { & $newProgram install } finally { $env:MYPAY_DIR = $oldDir }
      if ($LASTEXITCODE) { throw 'see the reason above.' }
      $password = Select-String '^ADMIN_PASSWORD=(.+)' (Join-Path $dir 'config\mypay.env') |
        ForEach-Object { $_.Matches[0].Groups[1].Value }
      if ($password) { Write-Host "`nDashboard password: $password" }
      Write-Host "Your data is in $dir. Keep this folder private."
      Write-Host 'To update, run the same command again.'
      return
    }

    if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
      throw 'Docker is not installed. Get Docker Desktop at https://www.docker.com/products/docker-desktop/ , open it and run this command again.'
    }
    cmd /c 'docker info >nul 2>&1'
    if ($LASTEXITCODE) { throw 'Docker is not running. Open Docker Desktop, wait until it is ready and run this command again.' }

    New-Item -ItemType Directory -Force $dir | Out-Null
    Invoke-WebRequest "$release/docker-compose.yml" -OutFile $newCompose -UseBasicParsing

    Write-Host 'Downloading Mypay, the first time can take a few minutes...'
    docker compose -f $newCompose pull
    if ($LASTEXITCODE) { throw 'Could not download Mypay. Check your network and run this command again.' }

    # Version 0.1 kept the transactions in Redis.
    if ((Test-Path $compose) -and -not (Test-Path (Join-Path $dir 'config\mypay.db')) -and
      ((docker compose -f $compose config --services) -contains 'redis')) {
      Write-Host 'Moving the transaction history from Redis to the new version...'
      # cmd, because PowerShell 5.1 pipes and redirects break accents
      $env:MYPAY_OLD = $compose
      $env:MYPAY_NEW = $newCompose
      $env:MYPAY_PAYMENTS = $paymentsFile
      docker compose -f $compose up -d redis
      Start-Sleep 2
      cmd /c 'docker compose -f "%MYPAY_OLD%" exec -T redis redis-cli --raw get payments > "%MYPAY_PAYMENTS%"'
      if ($LASTEXITCODE) { throw 'Could not read the transaction history from Redis. Your old data is untouched, run this command again.' }
      cmd /c 'docker compose -f "%MYPAY_NEW%" run --rm -T app mypay import-payments < "%MYPAY_PAYMENTS%"'
      if ($LASTEXITCODE) { throw 'Could not move the transaction history to the new version. Your old data is untouched, run this command again.' }
    }

    Move-Item -Path $newCompose -Destination $compose -Force
    docker compose -f $compose up -d --no-build --remove-orphans
    if ($LASTEXITCODE) { throw "Could not start Mypay. If another program uses port 3001, add the line PORT=3002 to $dir\.env and run this command again." }

    $url = "http://$(docker compose -f $compose port app 3001)"
    $ready = $false
    for ($i = 0; $i -lt 60 -and -not $ready; $i++) {
      curl.exe -s -o NUL $url
      $ready = $LASTEXITCODE -eq 0
      if (-not $ready) { Start-Sleep 1 }
    }
    if (-not $ready) { throw "Mypay did not start. To see why: docker compose -f `"$compose`" logs --tail 50 app" }

    $password = docker compose -f $compose exec -T app cat config/mypay.env |
      Select-String '^ADMIN_PASSWORD=(.+)' | ForEach-Object { $_.Matches[0].Groups[1].Value }
    Write-Host "`nMypay is running: $url" -ForegroundColor Green
    if ($password) { Write-Host "Dashboard password: $password" }
    # Docker starts Mypay again by itself, but only once Docker Desktop is running.
    cmd /c 'docker desktop version >nul 2>&1'
    if (-not $LASTEXITCODE) {
      Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' 'Docker Desktop for Mypay' 'conhost.exe --headless docker.exe desktop start'
      Write-Host 'Docker Desktop now starts when you log in. To undo: Task Manager > Startup apps > Docker Desktop for Mypay'
    } else {
      Write-Host 'To keep Mypay always on, set Docker to start when you log in.'
    }
    Write-Host "Your data is in $dir. Keep this folder private."
    Write-Host 'To update, run the same command again.'
  } catch {
    Write-Host "`nInstallation failed: $($_.Exception.Message)" -ForegroundColor Red
  } finally {
    Remove-Item -Path $newProgram, $newCompose, $paymentsFile -Force -ErrorAction SilentlyContinue
    Remove-Item Env:MYPAY_OLD, Env:MYPAY_NEW, Env:MYPAY_PAYMENTS -ErrorAction SilentlyContinue
  }
}
