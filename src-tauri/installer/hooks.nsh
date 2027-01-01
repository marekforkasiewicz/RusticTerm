; Shows the version on the welcome page and in the window title.
; This file is included before the template defines VERSION; the value is
; filled in when the text is used.
!define MUI_WELCOMEPAGE_TITLE "$(MUI_TEXT_WELCOME_INFO_TITLE) ${VERSION}"
!macro NSIS_HOOK_PREFINISHPAGE
  ; Do not use $(^SetupCaption) here: Caption redefines it, which recurses forever.
  Caption "${PRODUCTNAME} ${VERSION}"
!macroend
