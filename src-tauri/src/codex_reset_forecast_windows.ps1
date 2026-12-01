$ErrorActionPreference = 'Stop'

function Write-ResetForecastTrace([string]$Message)
{
    try
    {
        [Console]::Error.WriteLine("lite-log codex_reset_forecast $Message")
    }
    catch {}
}

function Read-CodexResetForecast
{
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $trace = ${function:Write-ResetForecastTrace}
    $uri = [uri]'https://codex-resets.com/api/v1/status'
    $version = if ($env:TOKEN_MONITOR_LITE_VERSION) { $env:TOKEN_MONITOR_LITE_VERSION } else { '0.0.0' }
    $headers = @{
        'Accept' = 'application/json'
        'User-Agent' = "TokenMonitorLite/$version (+https://github.com/Javis603/token-monitor)"
    }
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    try
    {
        # Invoke-LiteHttpRequest keeps redirects disabled and applies app/system proxy routing.
        $response = Invoke-LiteHttpRequest -Uri $uri -Headers $headers -TimeoutMs 6000 -Trace $trace
        $status = [int]$response.Status
        & $trace "http status=$status elapsed_ms=$($elapsed.ElapsedMilliseconds)"
        if ($status -eq 200)
        {
            if ([string]::IsNullOrWhiteSpace($response.Text))
            {
                & $trace 'response result=empty_body'
                ConvertTo-Json -Compress -InputObject @{ ok = $false; error = 'Empty response' }
                return
            }
            ConvertTo-Json -Compress -InputObject @{ ok = $true; body = $response.Text }
            return
        }
        ConvertTo-Json -Compress -InputObject @{ ok = $false; error = "HTTP $status" }
    }
    catch
    {
        $code = '{0:X8}' -f $_.Exception.GetBaseException().HResult
        & $trace "failure hresult=0x$code elapsed_ms=$($elapsed.ElapsedMilliseconds)"
        $message = $_.Exception.Message
        if ([string]::IsNullOrWhiteSpace($message)) { $message = 'Request failed' }
        ConvertTo-Json -Compress -InputObject @{ ok = $false; error = $message }
    }
}
