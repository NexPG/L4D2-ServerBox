# Bundled 32-bit runtime libraries

These two files are the 32-bit GCC runtime libraries from Rocky Linux 9.8:

- `libstdc++.so.6` — `libstdc++-11.5.0-17.el9_9.i686` (GLIBCXX up to 3.4.29)
- `libgcc_s.so.1` — `libgcc-11.5.0-17.el9_9.i686`

They are copied into the derived `l4d2-serverbox:runtime-*` image over the
older libraries bundled with Left 4 Dead 2, so current MetaMod:Source and
SourceMod builds can load in the Rocky Linux 9 container.

The GCC runtime libraries are covered by GPL-3.0-or-later **with the GCC
Runtime Library Exception**; the source is available from the GCC project and
the Rocky Linux source packages. They are redistributed here as runtime
dependencies of the server, not linked into the utility's own code.
