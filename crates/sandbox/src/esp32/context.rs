use core::arch::global_asm;
use core::mem::offset_of;

#[repr(C)]
pub struct Context {
    pub ar: [u32; 64],
    sar: u32,
    pub lbeg: u32,
    pub lend: u32,
    pub lcount: u32,
    br: u32,
    scompare1: u32,
    acclo: u32,
    acchi: u32,
    m: [u32; 4],
    threadptr: u32,
    pub windowbase: u32,
    pub windowstart: u32,
    pub exccause: u32,
    pub excvaddr: u32,
    pub depc: u32,
    excsave1: u32,
    pub ps: u32,
    pub vector: u32,
    pub epc: [u32; 7],
    pub eps: [u32; 6],
    pub pc: u32,
    pub pid: u32,
    pub vectors: u32,
    pub code: *const u32,
    k_a0: u32,
    k_a1: u32,
    k_ps: u32,
    k_vecbase: u32,
    k_cpenable: u32,
    k_threadptr: u32,
    k_intenable: u32,
    k_ccompare: [u32; 3],
    pub in_user: u32,
    pub exits: u32,
    pub entered: u32,
    pub left: u32,
}

impl Context {
    pub const EMPTY: Context = unsafe { core::mem::zeroed() };
}

pub const VECTOR_STUCK: u32 = 8;
pub const VECTOR_DOUBLE: u32 = 9;
pub const LEVEL2: u32 = 0x180;
pub const LEVEL6: u32 = 0x280;

extern "C" {
    pub fn k32s_enter(ctx: *mut Context);
    pub fn k32s_gate();
    pub fn k32s_reborn();
    pub fn k32s_parked();
}
#[no_mangle]
pub static mut k32s_page: *mut u32 = core::ptr::null_mut();
#[no_mangle]
pub static mut k32s_page_owner: *mut Context = core::ptr::null_mut();
#[no_mangle]
pub static mut k32s_current: *mut Context = core::ptr::null_mut();

#[no_mangle]
pub static mut k32s_closed: u32 = 0;

#[no_mangle]
pub static mut k32s_window: [u32; 2] = [0; 2];

global_asm!(
    r#"
    .macro to_gate n
    wsr.misc2 a0
    rsil    a0, 15
    memw
    wsr.misc1 a0
    movi    a0, \n
    wsr.misc0 a0
    l32r    a0, .Lgate_addr
    jx      a0
    .endm

    .section .iram1.k32s_vectors, "ax"
    .align  4
    .global k32s_vectors
k32s_vectors:
    s32e    a0, a5, -16
    s32e    a1, a5, -12
    s32e    a2, a5, -8
    s32e    a3, a5, -4
    rfwo
    .org    k32s_vectors + 0x30
.Lgate_addr:
    .word   k32s_gate
.Lpid_regs:
    .word   0x3FF1F000

    .org    k32s_vectors + 0x40
.Lunderflow4:
    l32e    a0, a5, -16
    l32e    a1, a5, -12
    l32e    a2, a5, -8
    l32e    a3, a5, -4
    rfwu

    .org    k32s_vectors + 0x80
    s32e    a0, a9, -16
    l32e    a0, a1, -12
    s32e    a1, a9, -12
    s32e    a2, a9, -8
    s32e    a3, a9, -4
    s32e    a4, a0, -32
    s32e    a5, a0, -28
    s32e    a6, a0, -24
    s32e    a7, a0, -20
    rfwo

    .org    k32s_vectors + 0xC0
.Lunderflow8:
    l32e    a0, a9, -16
    l32e    a1, a9, -12
    l32e    a2, a9, -8
    l32e    a7, a1, -12
    l32e    a3, a9, -4
    l32e    a4, a7, -32
    l32e    a5, a7, -28
    l32e    a6, a7, -24
    l32e    a7, a7, -20
    rfwu

    .org    k32s_vectors + 0x100
    s32e    a0, a13, -16
    l32e    a0, a1, -12
    s32e    a1, a13, -12
    s32e    a2, a13, -8
    s32e    a3, a13, -4
    s32e    a4, a0, -48
    s32e    a5, a0, -44
    s32e    a6, a0, -40
    s32e    a7, a0, -36
    s32e    a8, a0, -32
    s32e    a9, a0, -28
    s32e    a10, a0, -24
    s32e    a11, a0, -20
    rfwo

    .org    k32s_vectors + 0x140
.Lunderflow12:
    l32e    a0, a13, -16
    l32e    a1, a13, -12
    l32e    a2, a13, -8
    l32e    a11, a1, -12
    l32e    a3, a13, -4
    l32e    a4, a11, -48
    l32e    a5, a11, -44
    l32e    a6, a11, -40
    l32e    a7, a11, -36
    l32e    a8, a11, -32
    l32e    a9, a11, -28
    l32e    a10, a11, -24
    l32e    a11, a11, -20
    rfwu

    .org    k32s_vectors + 0x180
    to_gate 2
    .org    k32s_vectors + 0x1C0
    to_gate 3
    .org    k32s_vectors + 0x200
    to_gate 4
    .org    k32s_vectors + 0x240
    to_gate 5
    .org    k32s_vectors + 0x280
    to_gate 6
    .org    k32s_vectors + 0x2C0
    to_gate 7

    .org    k32s_vectors + 0x300
    j       .Llevel1
    .org    k32s_vectors + 0x340
.Llevel1:
    wsr.excsave1 a0
    rsr.exccause a0
    bnei    a0, 5, 1f
    j       .Lalloca
1:  rsil    a0, 15
    memw
    wsr.misc1 a0
    rsr.excsave1 a0
    wsr.misc2 a0
    movi    a0, 1
    wsr.misc0 a0
    l32r    a0, .Lgate_addr
    jx      a0

    .org    k32s_vectors + 0x3C0
    to_gate 9

    .org    k32s_vectors + 0x400
.Lalloca:
    rsr.windowbase a0
    rotw    -1
    rsr.ps  a2
    extui   a3, a2, 8, 4
    xor     a3, a3, a4
    rsr.excsave1 a4
    slli    a3, a3, 8
    xor     a2, a2, a3
    wsr.ps  a2
    rsync
    bbsi    a4, 31, 1f
    j       .Lunderflow4
1:  rotw    -1
    bbsi    a8, 30, 2f
    j       .Lunderflow8
2:  rotw    -1
    j       .Lunderflow12

    .align  4
    .global k32s_drop
k32s_drop:
    l32r    a0, .Lpid_regs
    movi    a1, 1
    memw
    s32i    a1, a0, 0x4C
    memw
    .rept 32
    nop
    .endr
    rsr.misc1 a0
    wsr.lcount a0
    rsr.misc2 a0
    rsr.misc3 a1
    rfi     5
    .align  4
    // Fail assembly if vectors grow into the program area.
    .org    k32s_vectors + {vector_bytes}
k32s_vectors_end:
    "#,
    vector_bytes = const loader::IRAM_CODE.start - super::VECTOR_PAGE as u32,
);

global_asm!(
    r#"
    .macro save_sr sr, off
    rsr.\sr a1
    s32i    a1, a0, \off
    .endm
    .macro load_sr sr, off
    l32i    a1, a0, \off
    wsr.\sr a1
    .endm

    .section .iram1.k32s, "ax"
    .align  4
.Lcurrent:
    .word   k32s_current
.Lpid_regs2:
    .word   0x3FF1F000
.Ldrop_offset:
    .word   k32s_drop - k32s_vectors
.Lpage:
    .word   k32s_page
.Lpage_owner:
    .word   k32s_page_owner
.Lvectors:
    .word   k32s_vectors
.Lvectors_words:
    .word   (k32s_vectors_end - k32s_vectors) / 4
.Lpage_table:
    .word   0x3FF00504
.Lwindow:
    .word   k32s_window
.Lclosed:
    .word   k32s_closed
.Lcache_ctrl1:
    .word   0x3FF0005C
.Lcache_state:
    .word   0x3FF00418
.Lapb_reg:
    .word   0x3FF40078

    .global k32s_enter
    .type   k32s_enter, @function
    .align  4
k32s_enter:
    entry   a1, 48
    rsil    a3, 15
    s32i    a3, a2, {k_ps}
    s32i    a0, a2, {k_a0}
    s32i    a1, a2, {k_a1}
    l32r    a3, .Lclosed
4:  memw
    l32i    a4, a3, 0
    bnez    a4, 4b
    and     a12, a12, a12
    .rept 4
    rotw    3
    and     a12, a12, a12
    .endr
    rotw    4
    movi    a3, 15
    wsr.ps  a3
    rsync
    l32r    a3, .Lcurrent
    s32i    a2, a3, 0
    mov     a0, a2
    save_sr vecbase, {k_vecbase}
    save_sr cpenable, {k_cpenable}
    save_sr intenable, {k_intenable}
    save_sr ccompare0, {k_ccompare0}
    save_sr ccompare1, {k_ccompare1}
    save_sr ccompare2, {k_ccompare2}
    rur.threadptr a1
    s32i    a1, a0, {k_threadptr}

    l32r    a4, .Lpage
    l32i    a4, a4, 0
    l32r    a5, .Lvectors
    l32r    a6, .Lvectors_words
    l32r    a7, .Lpage_owner
    l32i    a8, a7, 0
    s32i    a0, a7, 0
    beq     a8, a0, .Lsame_owner
    l32i    a8, a0, {code}
    addx4   a9, a6, a4
    movi    a10, {code_words}
    beqz    a8, .Lclear_code
.Lcopy_code:
    l32i    a11, a8, 0
    s32i    a11, a9, 0
    addi    a8, a8, 4
    addi    a9, a9, 4
    addi    a10, a10, -1
    bnez    a10, .Lcopy_code
    j       1f
.Lclear_code:
    s32i    a8, a9, 0
    addi    a9, a9, 4
    addi    a10, a10, -1
    bnez    a10, .Lclear_code
    j       1f
.Lsame_owner:
    l32r    a7, .Ldrop_offset
    add     a4, a4, a7
    add     a5, a5, a7
    srli    a7, a7, 2
    sub     a6, a6, a7
1:  l32i    a8, a5, 0
    s32i    a8, a4, 0
    addi    a4, a4, 4
    addi    a5, a5, 4
    addi    a6, a6, -1
    bnez    a6, 1b
    l32r    a4, .Lpage
    l32i    a4, a4, 0
    extui   a4, a4, 13, 4
    l32r    a5, .Lpage_table
    addx4   a5, a4, a5
    l32i    a1, a0, {pid}
    slli    a6, a1, 4
    or      a6, a6, a4
    memw
    s32i    a6, a5, 0
    memw
    isync

    l32r    a2, .Lpid_regs2
    l32i    a1, a0, {pid}
    movi    a3, 0
    memw
    s32i    a1, a2, 0x48
    s32i    a3, a2, 0x20
    memw
    wsr.cpenable a3
    load_sr vecbase, {vectors}
    load_sr sar, {sar}
    load_sr lbeg, {lbeg}
    load_sr lend, {lend}
    load_sr br, {br}
    load_sr scompare1, {scompare1}
    load_sr acclo, {acclo}
    load_sr acchi, {acchi}
    load_sr m0, {m0}
    load_sr m1, {m1}
    load_sr m2, {m2}
    load_sr m3, {m3}
    load_sr epc1, {epc1}
    load_sr excsave1, {excsave1}
    load_sr exccause, {exccause}
    load_sr epc5, {pc}
    load_sr eps5, {ps}
    l32i    a1, a0, {threadptr}
    wur.threadptr a1
    movi    a1, 1
    s32i    a1, a0, {in_user}
    save_sr ccount, {entered}
    l32r    a2, .Lwindow
    l32r    a3, .Lcache_ctrl1
    l32i    a1, a0, {code}
    beqz    a1, .Lopen_flash
    addi    a2, a2, 4
.Lopen_flash:
    l32i    a1, a2, 0
    memw
    s32i    a1, a3, 0
    memw
    isync

    l32i    a2, a0, {windowstart}
    l32i    a3, a0, {windowbase}
    wsr.misc0 a0
    wsr.windowstart a2
    wsr.windowbase a3
    rsync
    .rept 3
    rotw    4
    rsr.misc0 a0
    addi    a0, a0, 64
    wsr.misc0 a0
    l32i    a1, a0, 4
    l32i    a2, a0, 8
    l32i    a3, a0, 12
    l32i    a4, a0, 16
    l32i    a5, a0, 20
    l32i    a6, a0, 24
    l32i    a7, a0, 28
    l32i    a8, a0, 32
    l32i    a9, a0, 36
    l32i    a10, a0, 40
    l32i    a11, a0, 44
    l32i    a12, a0, 48
    l32i    a13, a0, 52
    l32i    a14, a0, 56
    l32i    a15, a0, 60
    l32i    a0, a0, 0
    .endr
    rotw    4
    rsr.misc0 a0
    addi    a0, a0, -96
    addi    a0, a0, -96
    load_sr misc1, {lcount}
    load_sr misc2, 0
    load_sr misc3, 4
    l32i    a2, a0, 8
    l32i    a3, a0, 12
    l32i    a4, a0, 16
    l32i    a5, a0, 20
    l32i    a6, a0, 24
    l32i    a7, a0, 28
    l32i    a8, a0, 32
    l32i    a9, a0, 36
    l32i    a10, a0, 40
    l32i    a11, a0, 44
    l32i    a12, a0, 48
    l32i    a13, a0, 52
    l32i    a14, a0, 56
    l32i    a15, a0, 60
    l32i    a0, a0, {vectors}
    l32r    a1, .Ldrop_offset
    add     a0, a0, a1
    jx      a0

    .align  4
    .global k32s_gate
k32s_gate:
    rsr.lcount a0
    wsr.misc3 a0
    movi    a0, 0
    wsr.lcount a0
    isync
    .rept 32
    nop
    .endr
    l32r    a0, .Lcurrent
    l32i    a0, a0, 0
    s32i    a1, a0, 4
    s32i    a2, a0, 8
    s32i    a3, a0, 12
    s32i    a4, a0, 16
    s32i    a5, a0, 20
    s32i    a6, a0, 24
    s32i    a7, a0, 28
    s32i    a8, a0, 32
    s32i    a9, a0, 36
    s32i    a10, a0, 40
    s32i    a11, a0, 44
    s32i    a12, a0, 48
    s32i    a13, a0, 52
    s32i    a14, a0, 56
    s32i    a15, a0, 60
    movi    a1, 15
    wsr.ps  a1
    rsync
    load_sr vecbase, {k_vecbase}
    rsync
    save_sr ccount, {left}
    save_sr misc0, {vector}
    save_sr misc1, {ps}
    save_sr misc2, 0
    save_sr misc3, {lcount}
    save_sr windowbase, {windowbase}
    save_sr windowstart, {windowstart}
    save_sr sar, {sar}
    save_sr lbeg, {lbeg}
    save_sr lend, {lend}
    save_sr br, {br}
    save_sr scompare1, {scompare1}
    save_sr acclo, {acclo}
    save_sr acchi, {acchi}
    save_sr m0, {m0}
    save_sr m1, {m1}
    save_sr m2, {m2}
    save_sr m3, {m3}
    save_sr exccause, {exccause}
    save_sr excvaddr, {excvaddr}
    save_sr depc, {depc}
    save_sr excsave1, {excsave1}
    save_sr epc1, {epc1}
    save_sr epc2, {epc1}+4
    save_sr epc3, {epc1}+8
    save_sr epc4, {epc1}+12
    save_sr epc5, {epc1}+16
    save_sr epc6, {epc1}+20
    save_sr epc7, {epc1}+24
    save_sr eps2, {eps2}
    save_sr eps3, {eps2}+4
    save_sr eps4, {eps2}+8
    save_sr eps5, {eps2}+12
    save_sr eps6, {eps2}+16
    save_sr eps7, {eps2}+20
    rur.threadptr a1
    s32i    a1, a0, {threadptr}
    wsr.misc0 a0
    .rept 3
    rotw    4
    wsr.misc1 a0
    rsr.misc0 a0
    addi    a0, a0, 64
    wsr.misc0 a0
    s32i    a1, a0, 4
    s32i    a2, a0, 8
    s32i    a3, a0, 12
    s32i    a4, a0, 16
    s32i    a5, a0, 20
    s32i    a6, a0, 24
    s32i    a7, a0, 28
    s32i    a8, a0, 32
    s32i    a9, a0, 36
    s32i    a10, a0, 40
    s32i    a11, a0, 44
    s32i    a12, a0, 48
    s32i    a13, a0, 52
    s32i    a14, a0, 56
    s32i    a15, a0, 60
    save_sr misc1, 0
    .endr
    rotw    4

    .macro fix_timer sr, off
    l32i    a1, a0, \off
    rsr.\sr a2
    beq     a1, a2, 1f
    wsr.\sr a1
1:
    .endm
    fix_timer ccompare0, {k_ccompare0}
    fix_timer ccompare1, {k_ccompare1}
    fix_timer ccompare2, {k_ccompare2}

    .macro close_window
    l32r    a2, .Lapb_reg
    l32r    a3, .Lcache_state
2:  memw
    l32i    a4, a2, 0
    l32i    a5, a3, 0
    extui   a5, a5, 7, 12
    bnei    a5, 1, 2b
    l32r    a2, .Lwindow
    l32r    a3, .Lcache_ctrl1
    l32i    a1, a2, 4
    memw
    s32i    a1, a3, 0
    memw
    isync
    movi    a1, 0
    s32i    a1, a0, {in_user}
    .endm

.Lback_to_kernel:
    close_window
    l32i    a1, a0, {exits}
    addi    a1, a1, 1
    s32i    a1, a0, {exits}
    load_sr intenable, {k_intenable}
    load_sr cpenable, {k_cpenable}
    l32i    a1, a0, {k_threadptr}
    wur.threadptr a1
    rsr.windowbase a1
    ssl     a1
    movi    a2, 1
    sll     a2, a2
    wsr.windowstart a2
    rsync
    l32i    a2, a0, {k_ps}
    l32i    a1, a0, {k_a1}
    l32i    a0, a0, {k_a0}
    wsr.ps  a2
    rsync
    retw

    .align  4
    .global k32s_reborn
k32s_reborn:
    movi    a0, 0
    wsr.lcount a0
    wsr.intenable a0
    movi    a0, 15
    wsr.ps  a0
    rsync
    movi    a0, 0
    wsr.windowbase a0
    rsync
    l32r    a0, .Lcurrent
    l32i    a0, a0, 0
    load_sr vecbase, {k_vecbase}
    rsync
    movi    a1, {stuck}
    s32i    a1, a0, {vector}
    rsr.ccount a1
    addi    a1, a1, -1
    wsr.ccompare1 a1
    wsr.ccompare2 a1
    addmi   a1, a1, 0x4000
    wsr.ccompare0 a1
    esync
    j       .Lback_to_kernel

    .align  4
    .global k32s_parked
k32s_parked:
    movi    a0, 0
    wsr.lcount a0
    wsr.intenable a0
    movi    a0, 15
    wsr.ps  a0
    rsync
    movi    a0, 0
    wsr.windowbase a0
    rsync
    l32r    a0, .Lcurrent
    l32i    a0, a0, 0
    close_window
3:  j       3b
    "#,
    k_ps = const offset_of!(Context, k_ps),
    k_a0 = const offset_of!(Context, k_a0),
    k_a1 = const offset_of!(Context, k_a1),
    k_vecbase = const offset_of!(Context, k_vecbase),
    k_cpenable = const offset_of!(Context, k_cpenable),
    k_intenable = const offset_of!(Context, k_intenable),
    k_threadptr = const offset_of!(Context, k_threadptr),
    k_ccompare0 = const offset_of!(Context, k_ccompare),
    k_ccompare1 = const offset_of!(Context, k_ccompare) + 4,
    k_ccompare2 = const offset_of!(Context, k_ccompare) + 8,
    pid = const offset_of!(Context, pid),
    vectors = const offset_of!(Context, vectors),
    code = const offset_of!(Context, code),
    code_words = const loader::IRAM_CODE.len / 4,
    sar = const offset_of!(Context, sar),
    lbeg = const offset_of!(Context, lbeg),
    lend = const offset_of!(Context, lend),
    lcount = const offset_of!(Context, lcount),
    br = const offset_of!(Context, br),
    scompare1 = const offset_of!(Context, scompare1),
    acclo = const offset_of!(Context, acclo),
    acchi = const offset_of!(Context, acchi),
    m0 = const offset_of!(Context, m),
    m1 = const offset_of!(Context, m) + 4,
    m2 = const offset_of!(Context, m) + 8,
    m3 = const offset_of!(Context, m) + 12,
    epc1 = const offset_of!(Context, epc),
    eps2 = const offset_of!(Context, eps),
    excsave1 = const offset_of!(Context, excsave1),
    exccause = const offset_of!(Context, exccause),
    excvaddr = const offset_of!(Context, excvaddr),
    depc = const offset_of!(Context, depc),
    pc = const offset_of!(Context, pc),
    ps = const offset_of!(Context, ps),
    threadptr = const offset_of!(Context, threadptr),
    windowstart = const offset_of!(Context, windowstart),
    windowbase = const offset_of!(Context, windowbase),
    vector = const offset_of!(Context, vector),
    in_user = const offset_of!(Context, in_user),
    exits = const offset_of!(Context, exits),
    entered = const offset_of!(Context, entered),
    left = const offset_of!(Context, left),
    stuck = const VECTOR_STUCK,
);
