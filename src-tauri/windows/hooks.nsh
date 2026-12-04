!macro NSIS_HOOK_POSTINSTALL
  IfFileExists "$PROGRAMFILES64\PawnIO\uninstall.exe" _pawnio_post_done
  IfFileExists "$INSTDIR\PawnIO_setup.exe" 0 _pawnio_post_done
    DetailPrint "Installing PawnIO hardware access driver..."
    ExecWait '"$INSTDIR\PawnIO_setup.exe" -install -silent'
    FileOpen $1 "$INSTDIR\.pawnio-installed" w
    FileClose $1
  _pawnio_post_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\.pawnio-installed" 0 _pawnio_uninst_done
  IfFileExists "$INSTDIR\PawnIO_setup.exe" 0 _pawnio_uninst_cleanup
    DetailPrint "Removing PawnIO hardware access driver..."
    ExecWait '"$INSTDIR\PawnIO_setup.exe" -uninstall -silent'
  _pawnio_uninst_cleanup:
    Delete "$INSTDIR\.pawnio-installed"
  _pawnio_uninst_done:
!macroend
