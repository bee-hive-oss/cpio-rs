# Origin of `tests/gnu_cpio_testsuite`

The files in `tests/gnu_cpio_testsuite/` are the official GNU cpio 2.15 Autotest suite (tests/*.at and the generated tests/testsuite script)
from GNU cpio 2.15, copied from the official tarball and not
modified.

- Upstream package: GNU cpio
- Version: 2.15
- Released: 14 January 2024
- Official download directory: <https://ftp.gnu.org/gnu/cpio/>
- Tarball: <https://ftp.gnu.org/gnu/cpio/cpio-2.15.tar.bz2>
- SHA-256: `937610b97c329a1ec9268553fb780037bcfff0dcffe9725ebc4fd9c1aa9075db`
- License of the imported tests: GNU GPL version 3, same as the upstream
  package (see the upstream COPYING in the tarball).

The SHA-256 was computed from the official tarball downloaded from
ftp.gnu.org. `tests/run_gnu_testsuite.sh` runs this suite against this
project's `cpio` binary. It does not modify the imported files.

17 AT_SETUP cases, including CVE-2015-1197 and CVE-2019-14866. Helper programs such as genfile.c are sources, not prebuilt binaries.
