      *> Clean-room FCD2 (100-byte) External File Handler copybook (`xfhfcd.cpy`).
       03  fcd-file-status.
           05  fcd-status-key-1            PIC X.
           05  fcd-status-key-2            PIC X.
           05  fcd-binary                  REDEFINES fcd-status-key-2
                                           PIC 9(2) COMP-X.
       03  fcd-length                      PIC 9(4) COMP-X VALUE 100.
       03  fcd-version                     PIC 9(2) COMP-X VALUE 0.
       03  fcd-organization                PIC 9(2) COMP-X.
           88  fcd--line-sequential-org    VALUE 0.
           88  fcd--sequential-org         VALUE 1.
           88  fcd--indexed-org            VALUE 2.
           88  fcd--relative-org           VALUE 3.
           88  fcd--determine-org          VALUE 255.
       03  fcd-access-mode                 PIC 9(2) COMP-X.
           88  fcd--sequential-access      VALUE 0.
           88  fcd--random-access          VALUE 1.
           88  fcd--dynamic-access         VALUE 2.
       03  fcd-open-mode                   PIC 9(2) COMP-X VALUE 128.
           88  fcd--open-input             VALUE 0.
           88  fcd--open-output            VALUE 1.
           88  fcd--open-i-o               VALUE 2.
           88  fcd--open-extend            VALUE 3.
           88  fcd--open-closed            VALUE 128.
       03  FILLER                          PIC X(2).
       03  fcd-name-length                 PIC 9(4) COMP-X.
       03  fcd-device-flag                 PIC 9(2) COMP-X.
       03  fcd-status-type                 PIC 9(2) COMP-X.
       03  fcd-other-flags                 PIC 9(2) COMP-X.
       03  fcd-data-compress               PIC 9(2) COMP-X.
       03  fcd-blocking                    PIC 9(2) COMP-X.
       03  fcd-record-mode                 PIC 9(2) COMP-X.
           88  fcd--recmode-variable       VALUE 0.
           88  fcd--recmode-fixed          VALUE 1.
       03  FILLER                          PIC X(4).
       03  fcd-key-id                      PIC 9(4) COMP-X.
       03  fcd-flags-1                     PIC 9(2) COMP-X.
       03  fcd-lock-mode                   PIC 9(2) COMP-X.
       03  fcd-key-length                  PIC 9(4) COMP-X.
       03  fcd-handle                      USAGE POINTER.
       03  fcd-flags-2                     PIC 9(2) COMP-X.
       03  fcd-mvs-flags                   PIC 9(2) COMP-X.
       03  fcd-current-rec-len             PIC 9(4) COMP-X.
       03  fcd-min-rec-length              PIC 9(4) COMP-X.
       03  fcd-session-id                  PIC 9(4) COMP-X.
       03  fcd-max-rec-length              PIC 9(4) COMP-X.
       03  fcd-record-address              USAGE POINTER.
       03  fcd-filename-address            USAGE POINTER.
       03  fcd-key-def-address             USAGE POINTER.
       03  fcd-col-seq-address             USAGE POINTER.
       03  fcd-rel-key                     PIC 9(18) COMP-X.
       03  fcd-relative-key                REDEFINES fcd-rel-key
                                           PIC 9(18) COMP-X.
       03  fcd-idxname-address             USAGE POINTER.
       03  fcd-idxname-length              PIC 9(4) COMP-X.
       03  fcd-config-flags                PIC 9(2) COMP-X.
       03  fcd-config-flags2               PIC 9(2) COMP-X.
       03  FILLER                          PIC X(2).
