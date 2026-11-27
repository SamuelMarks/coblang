      *> Clean-room COBOL POSIX errno function copybook.
      *> SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
       identification division.
       function-id. posix-errno.
       data division.
       linkage section.
       01 pe-msg                      pic x any length.
       01 pe-new-errno                binary-long.
       01 pe-ret                      binary-long.
       procedure division using pe-msg optional pe-new-errno
           returning pe-ret.
           if pe-new-errno is not omitted
               call "POSIX_SET_ERRNO" using by reference pe-new-errno
           end-if
           call "POSIX_GET_ERRNO" using
               by reference pe-ret
               by reference pe-msg
           goback.
       end function posix-errno.
