function Get-NaruCefToolsDir([string]$CheckoutRoot) {
  $gitFile = Join-Path $CheckoutRoot '.git'
  if (Test-Path -LiteralPath $gitFile -PathType Leaf) {
    # Linked worktrees keep their cache beside the common .git directory.
    # Read the worktree pointers directly so this also works on exFAT.
    $gitPointer = (Get-Content -LiteralPath $gitFile -Raw -Encoding UTF8).TrimEnd()
    if ($gitPointer -notmatch '^gitdir: (.+)$') {
      throw "Invalid Git worktree pointer: $gitFile"
    }
    $gitDir = [IO.Path]::Combine($CheckoutRoot, $Matches[1])
    $commonDirFile = Join-Path $gitDir 'commondir'
    if (Test-Path -LiteralPath $commonDirFile -PathType Leaf) {
      $commonPointer = (Get-Content -LiteralPath $commonDirFile -Raw -Encoding UTF8).TrimEnd()
      $commonDir = [IO.Path]::GetFullPath([IO.Path]::Combine($gitDir, $commonPointer))
      $CheckoutRoot = Split-Path -Parent $commonDir
    }
  }
  Join-Path $CheckoutRoot '.tools'
}
