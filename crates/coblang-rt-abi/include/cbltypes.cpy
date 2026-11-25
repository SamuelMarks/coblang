      *> Clean-room COBOL system typedefs for CBL_* runtime routines.
      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
       01 cblt-x1                     pic x is typedef.
       01 cblt-x1-comp5               pic x(1) comp-5 is typedef.
       01 cblt-x2-comp5               pic x(2) comp-5 is typedef.
       01 cblt-x4-comp5               pic x(4) comp-5 is typedef.
       01 cblt-x8-comp5               pic x(8) comp-5 is typedef.
       01 cblt-s1-comp5               pic s9(2) comp-5 is typedef.
       01 cblt-s2-comp5               pic s9(4) comp-5 is typedef.
       01 cblt-s4-comp5               pic s9(9) comp-5 is typedef.
       01 cblt-s8-comp5               pic s9(18) comp-5 is typedef.
       01 cblt-pointer                usage pointer is typedef.
       01 cblt-proc-pointer           usage procedure-pointer is typedef.
       01 cblt-prog-pointer           usage program-pointer is typedef.
       01 cblt-rtncode                pic s9(9) comp-5 is typedef.
       01 cblt-prog-info-params       is typedef.
          05 cblte-gpi-size           pic x(4) comp-5.
          05 cblte-gpi-flags          pic x(4) comp-5.
          05 cblte-gpi-handle         usage pointer.
          05 cblte-gpi-prog-id        usage pointer.
          05 cblte-gpi-attrs          pic x(4) comp-5.
