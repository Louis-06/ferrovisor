$ErrorActionPreference='Stop'
$a="C:\fvsrc\viogpu-wddm\viogpu3d\viogpu_adapter.cpp"
$t=[IO.File]::ReadAllText($a)
$crlf=$t.Contains("`r`n")
function N($x){ if($crlf){ return ($x -replace "`r?`n","`r`n") } else { return ($x -replace "`r`n","`n") } }
if($t -notmatch 'FV_HOSTPAGE'){
$old1=@'
ULONGLONG VioGpuAdapter::ShmemAlloc(SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
'@
$new1=@'
ULONGLONG VioGpuAdapter::ShmemAlloc(SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
    pages = (pages + 3) & ~3u; // FV_HOSTPAGE : pages hôte de 16 Kio (Apple Silicon), offsets et tailles alignés
'@
if(-not $t.Contains((N $old1))){throw "old1"}
$t=$t.Replace((N $old1),(N $new1))
$old2=@'
    ULONG index = RtlFindClearBitsAndSet(&m_ShmemBitmap, pages, m_ShmemSearchBase);
    if (index == 0xFFFFFFFF)
    {
        index = RtlFindClearBitsAndSet(&m_ShmemBitmap, pages, 0);
    }
'@
$new2=@'
    ULONG index = 0xFFFFFFFF;
    for (ULONG pass = 0; pass < 2 && index == 0xFFFFFFFF; pass++)
    {
        ULONG from = pass == 0 ? m_ShmemSearchBase : 0;
        for (;;)
        {
            from = (from + 3) & ~3u;
            ULONG r = RtlFindClearBits(&m_ShmemBitmap, pages, from);
            if (r == 0xFFFFFFFF)
            {
                break;
            }
            if ((r & 3) == 0)
            {
                RtlSetBits(&m_ShmemBitmap, r, pages);
                index = r;
                break;
            }
            from = r + 1;
        }
    }
'@
if(-not $t.Contains((N $old2))){throw "old2"}
$t=$t.Replace((N $old2),(N $new2))
$old3=@'
VOID VioGpuAdapter::ShmemFree(ULONGLONG offset, SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
'@
$new3=@'
VOID VioGpuAdapter::ShmemFree(ULONGLONG offset, SIZE_T size)
{
    ULONG pages = (ULONG)((size + PAGE_SIZE - 1) >> PAGE_SHIFT);
    if (pages == 0)
    {
        pages = 1;
    }
    pages = (pages + 3) & ~3u; // FV_HOSTPAGE
'@
if(-not $t.Contains((N $old3))){throw "old3"}
$t=$t.Replace((N $old3),(N $new3))
[IO.File]::WriteAllText($a,$t)
}
$b="C:\fvsrc\viogpu-wddm\viogpu3d\viogpu_allocation.cpp"
$u=[IO.File]::ReadAllText($b)
if($u -notmatch 'FV_HOSTPAGE'){
$o="    m_Blob.Created = residencyOnly ? TRUE : FALSE;`r`n    m_Size = size;"
if(-not $u.Contains($o)){ $o=$o.Replace("`r`n","`n") }
if(-not $u.Contains($o)){throw "oldb"}
$n=$o.Replace("m_Size = size;","m_Size = (size + 0x3fffull) & ~0x3fffull; // FV_HOSTPAGE : taille de blob multiple de la page hôte (16 Kio)")
$u=$u.Replace($o,$n)
[IO.File]::WriteAllText($b,$u)
}
"patched"
