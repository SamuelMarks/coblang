      *> Clean-room 180/216-byte pointer-width-adaptive default FCD3 External File Handler copybook (`xfhfcd.cpy`).
       03  fcd-file-status.
           05  fcd-status-key-1            PIC X.
           05  fcd-status-key-2            PIC X.
           05  fcd-binary                  REDEFINES fcd-status-key-2
                                           PIC X COMP-X.
      >>IF %64-BIT-POINTER IS DEFINED
       03  fcd-length                      PIC X(2) COMP-X VALUE 216.
      >>ELSE
       03  fcd-length                      PIC X(2) COMP-X VALUE 180.
      >>END-IF
       03  fcd-version                     PIC X COMP-X VALUE 1.
           78  fcd--version-number         VALUE 1.
       03  fcd-organization                PIC X COMP-X.
           78  fcd--line-sequential-org    VALUE 0.
           78  fcd--sequential-org         VALUE 1.
           78  fcd--indexed-org            VALUE 2.
           78  fcd--relative-org           VALUE 3.
           78  fcd--determine-org          VALUE 255.
       03  fcd-access-mode                 PIC X COMP-X.
           78  fcd--sequential-access      VALUE 0.
           78  fcd--dup-prime-access       VALUE 1.
           78  fcd--random-access          VALUE 4.
           78  fcd--dynamic-access         VALUE 8.
           78  fcd--status-defined         VALUE H"80".
       03  fcd-open-mode                   PIC X COMP-X VALUE 128.
           78  fcd--open-input             VALUE 0.
           78  fcd--open-output            VALUE 1.
           78  fcd--open-i-o               VALUE 2.
           78  fcd--open-extend            VALUE 3.
           78  fcd--open-max               VALUE 4.
           78  fcd--open-closed            VALUE 128.
       03  fcd-recording-mode              PIC X COMP-X.
           78  fcd--recmode-fixed          VALUE 0.
           78  fcd--recmode-variable       VALUE 1.
       03  fcd-file-format                 PIC X COMP-X.
           78  fcd--format-default         VALUE 0.
           78  fcd--format-cisam           VALUE 1.
           78  fcd--format-level2          VALUE 2.
           78  fcd--format-cobol2          VALUE 3.
           78  fcd--format-idx4            VALUE 4.
           78  fcd--format-idx8            VALUE 8.
           78  fcd--format-big             VALUE 10.
       03  fcd-device-flag                 PIC X COMP-X.
           78  fcd--normal-file            VALUE 0.
           78  fcd--device                 VALUE 1.
           78  fcd--stdin                  VALUE 2.
           78  fcd--stdout                 VALUE 3.
           78  fcd--pipe-in                VALUE 4.
           78  fcd--pipe-out               VALUE 5.
       03  fcd-lock-action                 PIC X COMP-X.
       03  fcd-data-compress               PIC X COMP-X.
       03  fcd-blocking                    PIC X COMP-X.
       03  fcd-additional-status           REDEFINES fcd-blocking
                                           PIC X COMP-X.
       03  fcd-idxcache-size               PIC X COMP-X.
       03  fcd-percent                     PIC X COMP-X.
       03  fcd-rec-count-set               REDEFINES fcd-percent
                                           PIC X COMP-X.
       03  fcd-block-size                  PIC X(2) COMP-X.
       03  fcd-flags-1                     PIC X COMP-X.
           78  fcd--cr-delimiter           VALUE H"80".
           78  fcd--nodetectlock-input     VALUE H"40".
           78  fcd--special-sequential     VALUE H"10".
           78  fcd--nodetectlock           VALUE H"04".
       03  fcd-flags-2                     PIC X COMP-X.
       03  fcd-mvs-flags                   PIC X COMP-X.
       03  fcd-status-type                 PIC X COMP-X.
       03  fcd-other-flags                 PIC X COMP-X.
           78  fcd--optional-file          VALUE H"80".
           78  fcd--not-optional           VALUE H"20".
           78  fcd--external-name          VALUE H"10".
           78  fcd--get-info               VALUE H"08".
           78  fcd--multiple-reel          VALUE H"02".
           78  fcd--line-advancing         VALUE H"01".
       03  fcd-trans-log                   PIC X COMP-X.
       03  fcd-locktypes                   PIC X COMP-X.
           78  fcd--interlang-locking      VALUE H"80".
           78  fcd--allow-readers          VALUE H"40".
           78  fcd--separate-lock-file     VALUE H"20".
           78  fcd--single-open            VALUE H"10".
           78  fcd--nfs-file-lock          VALUE H"08".
           78  fcd--nfs-file-lock-hp       VALUE H"04".
           78  fcd--nfs-file-locks         VALUE H"0C".
           78  fcd--sharing-bits           VALUE H"70".
       03  fcd-fs-flags                    PIC X COMP-X.
       03  fcd-config-flags                PIC X COMP-X.
       03  fcd-misc-flags                  PIC X COMP-X.
       03  fcd-config-flags2               PIC X COMP-X.
       03  fcd-lock-mode                   PIC X COMP-X.
           78  fcd--multilock-bit          VALUE H"80".
           78  fcd--writelock-bit          VALUE H"40".
           78  fcd--retry-open-bit         VALUE H"20".
           78  fcd--skip-lock-bit          VALUE H"10".
           78  fcd--retry-lock-bit         VALUE H"08".
           78  fcd--manual-lock-bit        VALUE H"04".
           78  fcd--auto-lock-bit          VALUE H"02".
           78  fcd--exclusive-bit          VALUE H"01".
       03  fcd-fsv2-flags                  PIC X COMP-X.
       03  fcd-idxcache-buffs              PIC X COMP-X.
       03  fcd-internal-flags-1            PIC X COMP-X.
       03  fcd-internal-flags-2            PIC X COMP-X.
       03  FILLER                          PIC X(14).
       03  fcd-nls-id                      PIC X(2) COMP-X.
       03  fcd-fs-file-id                  PIC X(2) COMP-X.
       03  fcd-retry-open-count            PIC X(2) COMP-X.
       03  fcd-name-length                 PIC X(2) COMP-X.
       03  fcd-idxname-length              PIC X(2) COMP-X.
       03  fcd-retry-count                 PIC X(2) COMP-X.
       03  fcd-key-id                      PIC X(2) COMP-X.
       03  fcd-line-count                  PIC X(2) COMP-X.
       03  fcd-use-files                   PIC X COMP-X.
       03  fcd-give-files                  PIC X COMP-X.
       03  fcd-key-length                  PIC X(2) COMP-X.
       03  FILLER                          PIC X(20).
       03  fcd-current-rec-len             PIC X(4) COMP-X.
       03  fcd-min-rec-length              PIC X(4) COMP-X.
       03  fcd-max-rec-length              PIC X(4) COMP-X.
       03  fcd-session-id                  PIC X(4) COMP-X.
       03  FILLER                          PIC X(24).
       03  fcd-reladdr-offset              PIC X(8) COMP-X.
       03  fcd-max-rel-key                 REDEFINES fcd-reladdr-offset
                                           PIC X(8) COMP-X.
       03  fcd-reladdr-big                 PIC X(8) COMP-X.
       03  fcd-rel-key                     REDEFINES fcd-reladdr-big
                                           PIC X(8) COMP-X.
       03  fcd-relative-key                REDEFINES fcd-reladdr-big
                                           PIC X(8) COMP-X.
       03  fcd-handle                      USAGE POINTER.
       03  fcd-record-address              USAGE POINTER.
       03  fcd-filename-address            USAGE POINTER.
       03  fcd-idxname-address             USAGE POINTER.
       03  fcd-key-def-address             USAGE POINTER.
       03  fcd-col-seq-address             USAGE POINTER.
       03  fcd-fildef-address              USAGE POINTER.
       03  fcd-df-sort-address             USAGE POINTER.
       03  FILLER                          USAGE POINTER.
