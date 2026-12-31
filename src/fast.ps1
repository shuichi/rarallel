# Loaded by -Command. Read the entire batch before starting native programs so
# a program reading stdin cannot consume the next command. Never parse the
# input as one script: an exit or a syntax error must affect only its own job.
$rarallelReader = [IO.StreamReader]::new([Console]::OpenStandardInput(), [Text.Encoding]::UTF8)
$rarallelFailures = 0
foreach ($rarallelCommand in $rarallelReader.ReadToEnd().Split([char]0)) {
    $rarallelJob = [PowerShell]::Create([System.Management.Automation.RunspaceMode]::CurrentRunspace)
    try {
        # Capture $? inside the pipeline. Explicit exit skips the appended
        # statement and leaves its status in LASTEXITCODE instead.
        $global:rarallelOk = $null
        $global:LASTEXITCODE = 0
        $rarallelScript = $rarallelCommand + [char]10 + '$global:rarallelOk=$?'
        $null = $rarallelJob.AddScript($rarallelScript, $false).AddCommand('Out-Default')
        try {
            $rarallelJob.Invoke()
        } finally {
            # A terminating error can follow earlier, non-terminating errors.
            foreach ($rarallelError in $rarallelJob.Streams.Error) {
                [Console]::Error.WriteLine($rarallelError)
            }
        }
        if ($global:rarallelOk -eq $false -or ($null -eq $global:rarallelOk -and $LASTEXITCODE -ne 0)) {
            $rarallelFailures++
        }
    } catch {
        [Console]::Error.WriteLine($_)
        $rarallelFailures++
    } finally {
        $rarallelJob.Dispose()
    }
}
exit [Math]::Min($rarallelFailures, 101)
