      *> Clean-room COBOL prototypes for CBL_* system routines.
      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
       identification division.
       program-id. CBL_GET_PROGRAM_INFO is prototype.
       data division.
       linkage section.
       01 p-function                  pic x(4) comp-5.
       01 p-param-block               pic x(28).
       01 p-name-buf                  pic x any length.
       01 p-name-len                  pic x(4) comp-5.
       01 p-status-code               pic s9(4) comp-5.
       procedure division using
           by value p-function
           by reference p-param-block
           by reference p-name-buf
           by reference p-name-len
           returning p-status-code.
       end program CBL_GET_PROGRAM_INFO.
