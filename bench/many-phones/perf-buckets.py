import sys, collections, re
tot=0; B=collections.Counter(); SC=collections.Counter(); P=collections.Counter(); KC=collections.Counter()
for line in open(sys.argv[1]):
    st, n = line.rsplit(' ',1); n=int(n); fr = st.split(';'); comm=fr[0]; tot+=n
    leaf=fr[-1]
    P[comm]+=n
    kern = leaf.endswith('_[k]') and 'codecache' not in leaf and '.aot' not in leaf
    # syscall: first frame that looks like __x64_sys_ / __do_sys / do_syscall
    sysn=None
    for f in fr:
        m=re.match(r'(__x64_sys_|__do_sys_|__se_sys_)(\w+?)_\[k\]',f)
        if m: sysn=m.group(2); break
    if kern:
        if comm=='swapper': cat='idle/swapper'
        elif comm.startswith('ksmd'): cat='kernel: KSM'
        elif sysn: cat='kernel: syscalls'; SC[(sysn)]+=n
        elif any('page_fault' in f for f in fr): cat='kernel: page faults'
        elif any('irq' in f or 'sysvec' in f for f in fr): cat='kernel: irq/IPI'
        elif any('schedule' in f for f in fr): cat='kernel: sched'
        else: cat='kernel: other'; KC[';'.join(x for x in fr[-3:])]+=n
    else:
        if 'a64:codecache' in leaf or '.aot' in leaf or '[JIT]' in leaf or leaf.startswith('[unknown]') and comm not in ('python3','mtlvk'):
            cat='guest code (translated ARM)'
        elif 'libarm64jit' in leaf or 'dynarmic' in leaf.lower(): cat='translator runtime (libarm64jit)'
        elif comm in ('darlingserver',) or comm.startswith('conn') and False: cat='darlingserver user'
        elif 'lvp' in leaf or 'llvmpipe' in leaf or 'lp_' in leaf or comm.startswith('llvmpipe') or comm.startswith('lavapipe'): cat='lavapipe'
        elif comm in ('mtlvk','m2v-complete') or comm.startswith('conn'): cat='mtlvk user'
        elif comm.startswith('python'): cat='bots (python)'
        else: cat='user other'
    B[cat]+=n
print('total samples',tot)
for k,v in B.most_common(): print(f"{100*v/tot:5.1f}% {k}")
print('-- syscalls (of total)')
for k,v in SC.most_common(15): print(f"{100*v/tot:5.2f}% {k}")
print('-- kernel other')
for k,v in KC.most_common(12): print(f"{100*v/tot:5.2f}% {k}")
