param([int]$X, [int]$Y, [int]$Width, [int]$Height)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -ReferencedAssemblies System.Windows.Forms, System.Drawing @'
using System.Windows.Forms;
public class ExpBackdrop : Form {
    protected override bool ShowWithoutActivation { get { return true; } }
    protected override CreateParams CreateParams {
        get { var p = base.CreateParams; p.ExStyle |= 0x08000000 | 0x80; return p; } // NOACTIVATE, TOOLWINDOW
    }
}
'@
[System.Windows.Forms.Application]::EnableVisualStyles()
$form = New-Object ExpBackdrop
$form.FormBorderStyle = 'None'
$form.ShowInTaskbar = $false
$form.TopMost = $true
$form.StartPosition = 'Manual'
$form.BackColor = [System.Drawing.Color]::FromArgb(0, 200, 0)
$form.Bounds = New-Object System.Drawing.Rectangle($X, $Y, $Width, $Height)
[System.Windows.Forms.Application]::Run($form)
