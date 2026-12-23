# The order of the code in the pre-translated image

iOS's code is translated ahead into one image that every program of a phone maps. Where a block of code lies in it
decides how fast it runs: a CPU fetches what comes next in memory ahead of time, and waits for what lies elsewhere.
`patches/x86sim/code-order-24B8117.gz` lists the blocks that a phone's programs ran, in the order in which they first
ran them, and the image has them in that order (`patches/x86sim/0044`). It holds addresses only, none of the code.

The list is for one runtime, iOS 27.2 (24B8117). For another one, or after a change of what a phone runs:

```bash
bench/code-order/record.sh A a.npz    # 15 minutes each, on a machine with agent-sim, a phone "p" and numpy
bench/code-order/record.sh B b.npz
bench/code-order/order.py write patches/x86sim/code-order-24B8117.gz ~/.cache/x86sim/jc-24B8117/aot/manifest.json a.npz b.npz
```

`record.sh` puts a translator in place that counts (`count-blocks.patch`), starts the phone without any translated code
and lets `tour.sh` use it. The two rounds use other pages, settings and orders. To see what a list does for code it was
not made from, write it from one of them and look at the other in the new image:

```bash
agent-sim setup                       # makes the image anew when the translator's version is another one
bench/code-order/order.py check ~/.cache/x86sim/jc-24B8117/*.aot b.npz
```

Images are only made anew when the version of the translator's code changes: with a new list, raise `kCodegenVersion` in
`patches/x86sim/0044` as well.
