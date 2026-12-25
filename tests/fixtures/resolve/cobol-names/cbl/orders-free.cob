*> PERFORM Ghost-Para is only a comment
identification division.
program-id. Orders-Free.
data division.
working-storage section.
    01 Handler          program-pointer.
    01 Target-Name      pic x(8) value "ORDALT".
    01 Loose-Name       pic x(8) value "ORDSUB".
    01 Mask             pic x(2) value X"0D". *> CALL "GHOST"
procedure division.
Init.
    perform until exit
        perform Load-Rows
        exit perform
    end-perform
    set Handler to entry "Orders-Callback"
    call Target-Name
    accept Loose-Name
    call Loose-Name
    goback.
Load-Rows.
    display "PERFORM Ghost-Para" Mask.
end program Orders-Free.

identification division.
program-id. Orders-Callback.
data division.
linkage section.
    01 Position-Row.
        02 Row-X         pic 9.
procedure division using
    Position-Row.
    move 1 to Row-X
    perform Load-Rows
    goback.
    Load-Rows.
        move 2 to Row-X.
end program Orders-Callback.
