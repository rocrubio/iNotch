; iNotch installer (Inno Setup 6.7 or later). Build it with installer\build.ps1,
; which passes the version from Cargo.toml.
;
; Per-user install: no admin rights, files in %LOCALAPPDATA%\Programs\iNotch,
; a Start menu entry and an uninstaller in Windows' Apps list.
;
; TestBuild makes a harmless copy to try the pages with, beside a real iNotch:
; another AppId and name, a scratch folder to install into (TestDir), a scratch
; data folder (TestData), a stand-in exe (TestExe), its own mutex and window
; names, and no shortcuts, no "Start with Windows" entry and no credentials.
;   ISCC /DTestBuild /DTestDir=... /DTestData=... /DTestExe=... iNotch.iss

#if Ver < EncodeVer(6, 7, 0)
  #error Inno Setup 6.7 or later is needed (dark pages): winget upgrade JRSoftware.InnoSetup
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

#ifdef TestBuild
  #define AppName "iNotch Test"
  #define AppGuid "{{B1E2C3D4-0000-4E57-9A11-7E57BD11D001}"
  #define InstallDir TestDir
  #define DataDir TestData
  #define TestTemp TestData + "-temp"
  #define AppExe TestExe
  #define AppMutexName "Local\iNotchTest.SingleInstance"
  #define WakeClass "iNotchTestWake"
  #define OutputName "iNotch-Test-Setup-" + AppVersion
#else
  #define AppName "iNotch"
  #define AppGuid "{{6F0A3E52-7C1B-4F7E-9B7A-2D3C9E4B1A80}"
  #define InstallDir "{localappdata}\Programs\iNotch"
  #define DataDir "{userappdata}\iNotch"
  #define AppExe "..\target\release\inotch.exe"
  ; As single_instance in src\main.rs and create_wake_window in src\platform.rs
  ; name them, in 0.1.0 and since.
  #define AppMutexName "Local\iNotch.SingleInstance"
  #define WakeClass "iNotchWake"
  #define OutputName "iNotch-Setup-" + AppVersion
#endif

[Setup]
AppId={#AppGuid}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=rocrubio
AppPublisherURL=https://github.com/rocrubio/iNotch
AppSupportURL=https://github.com/rocrubio/iNotch/issues
AppCopyright=Copyright (c) 2026 rocrubio
VersionInfoVersion={#AppVersion}
VersionInfoDescription={#AppName} Setup
PrivilegesRequired=lowest
DefaultDirName={#InstallDir}
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableWelcomePage=yes
DisableReadyPage=yes
ShowLanguageDialog=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
; Setup asks a running iNotch to quit itself (see CloseApp): no AppMutex prompt.
CloseApplications=no
SetupIconFile=inotch.ico
UninstallDisplayIcon={app}\inotch.ico
UninstallDisplayName={#AppName}
; One page of our own (see "Pages" in [Code]) on Apple's dark ground.
WizardStyle=modern dark hidebevels
WizardBackColor=#1C1C1E
WizardSizePercent=100
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\dist
OutputBaseFilename={#OutputName}

[Messages]
SetupWindowTitle={#AppName}
UninstallAppTitle={#AppName}

[Files]
; The logo on the setup page is the same file.
Source: "{#AppExe}"; DestDir: "{app}"; DestName: "inotch.exe"; Flags: ignoreversion
Source: "inotch.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion
; Copied from the Rust toolchain by build.ps1.
Source: "..\target\release\RUST-LIBRARY-NOTICES.html"; DestDir: "{app}"; Flags: ignoreversion

#ifndef TestBuild
[Icons]
Name: "{userprograms}\iNotch"; Filename: "{app}\inotch.exe"; IconFilename: "{app}\inotch.ico"; Comment: "A MacBook-style notch for Windows"
Name: "{userdesktop}\iNotch"; Filename: "{app}\inotch.exe"; IconFilename: "{app}\inotch.ico"; Tasks: desktopicon

[Registry]
; "Start with Windows" is set by the app itself; remove it on uninstall.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "iNotch"; Flags: uninsdeletevalue dontcreatekey
#endif

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Run]
Filename: "{app}\inotch.exe"; Description: "Open iNotch"; Flags: nowait postinstall skipifsilent

[Code]
// Pages
//
// Setup and Uninstall show one column of their own, "the stage", over Inno's
// window: logo, a few lines, a switch, a bar and two buttons. The controls are
// native ones (keyboard and screen readers work), painted here: Apple's dark
// colours, Windows' fonts. Sizes are those of a 96 dpi screen, through ScaleX
// and ScaleY.
const
  StageW = 440;
  StageH = 488;
  // The column the card, the bar and the buttons share.
  ColumnLeft = 60;
  ColumnW = 320;
  // Colours are $BBGGRR.
  Ink = $F7F5F5;       // label #F5F5F7
  Dim = $9F9898;       // secondary label #98989F
  Amber = $0A9FFF;     // orange #FF9F0A
  Blue = $FF840A;      // #0A84FF
  BlueHot = $FF9630;
  Green = $58D130;     // #30D158
  Grey = $3C3A3A;      // fill #3A3A3C
  GreyHot = $4A4848;
  Card = $2E2C2C;      // #2C2C2E
  Rim = $585454;
  // What a control is painted as.
  kStage = 0;
  kText = 1;
  kPrimary = 2;
  kQuiet = 3;
  kSwitch = 4;
  kBar = 5;
  // The window itself: not painted, only watched for its close button.
  kForm = 6;
  // What the stage shows.
  vMain = 0;
  vProgress = 1;
  vDone = 2;
  vError = 3;
  vStill = 4;
  // src\platform.rs: WM_APP + 2 on the wake window ends the event loop, as
  // "Quit iNotch" in the tray menu does.
  WM_APP_QUIT = $8002;
  HWND_MESSAGE = $FFFFFFFD;
  // How long iNotch gets to quit, and its hardware sampler to let go of the exe.
  QuitMs = 8000;

type
  TPaintMsg = record
    Wnd, Msg: Longword;
    WParam, LParam: Longint;
    Time: Longword;
    X, Y, Extra: Longint;
  end;

function SetWindowSubclass(Wnd, Proc, Id, Data: Longword): BOOL; external 'SetWindowSubclass@comctl32.dll stdcall';
function RemoveWindowSubclass(Wnd, Proc, Id: Longword): BOOL; external 'RemoveWindowSubclass@comctl32.dll stdcall';
function DefSubclassProc(Wnd, Msg: Longword; WParam, LParam: Longint): Longint; external 'DefSubclassProc@comctl32.dll stdcall';
function GetDC(Wnd: Longword): Longword; external 'GetDC@user32.dll stdcall';
function ReleaseDC(Wnd, DC: Longword): Integer; external 'ReleaseDC@user32.dll stdcall';
function ValidateRect(Wnd, Rect: Longword): BOOL; external 'ValidateRect@user32.dll stdcall';
function InvalidateRect(Wnd, Rect: Longword; Erase: BOOL): BOOL; external 'InvalidateRect@user32.dll stdcall';
function RedrawWindow(Wnd, Rect, Region, Flags: Longword): BOOL; external 'RedrawWindow@user32.dll stdcall';
function UpdateWindow(Wnd: Longword): BOOL; external 'UpdateWindow@user32.dll stdcall';
function GetClientRect(Wnd: Longword; var R: TRect): BOOL; external 'GetClientRect@user32.dll stdcall';
function GetWindowRect(Wnd: Longword; var R: TRect): BOOL; external 'GetWindowRect@user32.dll stdcall';
function IsWindowEnabled(Wnd: Longword): BOOL; external 'IsWindowEnabled@user32.dll stdcall';
function GetFocus: Longword; external 'GetFocus@user32.dll stdcall';
function GetWindowText(Wnd: Longword; Text: String; Max: Integer): Integer; external 'GetWindowTextW@user32.dll stdcall';
function DrawText(DC: Longword; Text: String; Len: Integer; var R: TRect; Format: Longword): Integer; external 'DrawTextW@user32.dll stdcall';
function FillRect(DC: Longword; var R: TRect; Brush: Longword): Integer; external 'FillRect@user32.dll stdcall';
function CreateSolidBrush(Color: Longint): Longword; external 'CreateSolidBrush@gdi32.dll stdcall';
function CreateCompatibleDC(DC: Longword): Longword; external 'CreateCompatibleDC@gdi32.dll stdcall';
function CreateCompatibleBitmap(DC: Longword; W, H: Integer): Longword; external 'CreateCompatibleBitmap@gdi32.dll stdcall';
function SelectObject(DC, Obj: Longword): Longword; external 'SelectObject@gdi32.dll stdcall';
function DeleteObject(Obj: Longword): BOOL; external 'DeleteObject@gdi32.dll stdcall';
function DeleteDC(DC: Longword): BOOL; external 'DeleteDC@gdi32.dll stdcall';
function GetStockObject(Index: Integer): Longword; external 'GetStockObject@gdi32.dll stdcall';
function RoundRect(DC: Longword; L, T, R, B, W, H: Integer): BOOL; external 'RoundRect@gdi32.dll stdcall';
function SetStretchBltMode(DC: Longword; Mode: Integer): Integer; external 'SetStretchBltMode@gdi32.dll stdcall';
function StretchBlt(DC: Longword; X, Y, W, H: Integer; Src: Longword; SX, SY, SW, SH: Integer; Rop: Longword): BOOL; external 'StretchBlt@gdi32.dll stdcall';
function SetBkMode(DC: Longword; Mode: Integer): Integer; external 'SetBkMode@gdi32.dll stdcall';
function SetTextColor(DC: Longword; Color: Longint): Longint; external 'SetTextColor@gdi32.dll stdcall';
function PrivateExtractIcons(FileName: String; Index, CX, CY: Integer; var Icon, Id: Longword; Count, Flags: Longword): Longword; external 'PrivateExtractIconsW@user32.dll stdcall';
function DrawIconEx(DC: Longword; X, Y: Integer; Icon: Longword; W, H: Integer; Step, Brush, Flags: Longword): BOOL; external 'DrawIconEx@user32.dll stdcall';
function SetForegroundWindow(Wnd: Longword): BOOL; external 'SetForegroundWindow@user32.dll stdcall';
function AllowSetForegroundWindow(Pid: Longword): BOOL; external 'AllowSetForegroundWindow@user32.dll stdcall';
function PeekMessage(var Msg: TPaintMsg; Wnd, Min, Max, Remove: Longword): BOOL; external 'PeekMessageW@user32.dll stdcall';
function TranslateMessage(var Msg: TPaintMsg): BOOL; external 'TranslateMessage@user32.dll stdcall';
function DispatchMessage(var Msg: TPaintMsg): Longint; external 'DispatchMessageW@user32.dll stdcall';
function DwmSetWindowAttribute(Wnd: Longword; Attribute: Longword; var Value: Longint; Size: Longword): Longint; external 'DwmSetWindowAttribute@dwmapi.dll stdcall';
function FindWindowEx(Parent, After: Longword; ClassName: String; WindowName: Longword): Longword; external 'FindWindowExW@user32.dll stdcall';
function CreateFile(FileName: String; Access, Share, Security, Disposition, Flags, Template: Longword): Longword; external 'CreateFileW@kernel32.dll stdcall';
function CloseHandle(Handle: Longword): BOOL; external 'CloseHandle@kernel32.dll stdcall';
function GetFileAttributes(FileName: String): Longword; external 'GetFileAttributesW@kernel32.dll stdcall';
#ifndef TestBuild
function CredDelete(Target: String; Kind, Flags: Longword): BOOL; external 'CredDeleteW@advapi32.dll stdcall';
#endif

var
  Host: TSetupForm;
  Stage: TPanel;
  Glyph, Title, Sub, Body, Note: TNewStaticText;
  Toggle: TNewCheckBox;
  Bar: TNewProgressBar;
  Primary, Secondary: TNewButton;
  View: Integer;
  Logo, Hot, PaintProc: Longword;
  Painted: array of Longword;
  Busy, Cancelled, Confirmed, Dismissed: Boolean;
  // What could not be deleted, for the last page.
  NotDeleted: String;

// The stage's ground, from #1C1C1E at the top to #141416.
function Ground(Y: Integer): Longint;
var
  C: Integer;
begin
  C := 28 - 8 * Y div ScaleY(StageH);
  Result := C + C * 256 + (C + 2) * 65536;
end;

procedure Fill(DC: Longword; L, T, W, H: Integer; Color: Longint);
var
  R: TRect;
  Brush: Longword;
begin
  R.Left := L;
  R.Top := T;
  R.Right := L + W;
  R.Bottom := T + H;
  Brush := CreateSolidBrush(Color);
  FillRect(DC, R, Brush);
  DeleteObject(Brush);
end;

// One rounded rectangle of Pill, inset by Inset on every side.
procedure RoundFill(DC: Longword; W, H, Radius, Inset: Integer; Color: Longint);
var
  Brush, Old: Longword;
begin
  Brush := CreateSolidBrush(Color);
  Old := SelectObject(DC, Brush);
  RoundRect(DC, Inset, Inset, W + 1 - Inset, H + 1 - Inset, (Radius - Inset) * 2, (Radius - Inset) * 2);
  SelectObject(DC, Old);
  DeleteObject(Brush);
end;

// A rounded rectangle with a two pixel ring (none if Ring = Color), drawn four
// times as large and scaled down to smooth it.
procedure Pill(DC: Longword; L, T, W, H, Radius: Integer; Color, Ring, Behind: Longint);
var
  Mem, Bmp, OldBmp, OldPen: Longword;
begin
  Mem := CreateCompatibleDC(DC);
  Bmp := CreateCompatibleBitmap(DC, W * 4, H * 4);
  OldBmp := SelectObject(Mem, Bmp);
  OldPen := SelectObject(Mem, GetStockObject(8));
  Fill(Mem, 0, 0, W * 4, H * 4, Behind);
  RoundFill(Mem, W * 4, H * 4, Radius * 4, 0, Ring);
  if Ring <> Color then
    RoundFill(Mem, W * 4, H * 4, Radius * 4, 8, Color);
  SetStretchBltMode(DC, 4);
  StretchBlt(DC, L, T, W, H, Mem, 0, 0, W * 4, H * 4, $CC0020);
  SelectObject(Mem, OldPen);
  SelectObject(Mem, OldBmp);
  DeleteObject(Bmp);
  DeleteDC(Mem);
end;

// The app's icon, from 256 pixels down, over the stage's ground. The icon is
// dark at the bottom, so it gets a thin grey edge of its own shape behind it.
procedure DrawLogo(DC: Longword);
var
  Mem, Bmp, Old, Brush, OldBrush, OldPen: Longword;
  Size, Top, Row: Integer;
begin
  Size := ScaleX(88);
  Top := ScaleY(40);
  Mem := CreateCompatibleDC(DC);
  Bmp := CreateCompatibleBitmap(DC, 256, 256);
  Old := SelectObject(Mem, Bmp);
  for Row := 0 to 255 do
    Fill(Mem, 0, Row, 256, 1, Ground(Top + Row * Size div 256));
  // The icon's square: 6 % in from each side, corners of 22 % (make_icon.py).
  Brush := CreateSolidBrush(Rim);
  OldBrush := SelectObject(Mem, Brush);
  OldPen := SelectObject(Mem, GetStockObject(8));
  RoundRect(Mem, 12, 12, 245, 245, 118, 118);
  SelectObject(Mem, OldPen);
  SelectObject(Mem, OldBrush);
  DeleteObject(Brush);
  DrawIconEx(Mem, 0, 0, Logo, 256, 256, 0, 0, 3);
  SetStretchBltMode(DC, 4);
  StretchBlt(DC, (ScaleX(StageW) - Size) div 2, Top, Size, Size, Mem, 0, 0, 256, 256, $CC0020);
  SelectObject(Mem, Old);
  DeleteObject(Bmp);
  DeleteDC(Mem);
end;

// An iOS switch: track and knob in one bitmap, so the knob's corners do not
// paint over the rounded end of the track. Behind is what surrounds the track.
procedure DrawSwitch(DC: Longword; L, T, W, H: Integer; On: Boolean; Behind: Longint);
var
  Mem, Bmp, OldBmp, OldPen, Brush, OldBrush: Longword;
  Face: Longint;
  Inset, Knob, X: Integer;
begin
  if On then
    Face := Green
  else
    Face := Grey;
  Mem := CreateCompatibleDC(DC);
  Bmp := CreateCompatibleBitmap(DC, W * 4, H * 4);
  OldBmp := SelectObject(Mem, Bmp);
  OldPen := SelectObject(Mem, GetStockObject(8));
  Fill(Mem, 0, 0, W * 4, H * 4, Behind);
  RoundFill(Mem, W * 4, H * 4, H * 2, 0, Face);
  Inset := ScaleY(2) * 4;
  Knob := H * 4 - 2 * Inset;
  if On then
    X := W * 4 - Inset - Knob
  else
    X := Inset;
  Brush := CreateSolidBrush($FFFFFF);
  OldBrush := SelectObject(Mem, Brush);
  RoundRect(Mem, X, Inset, X + Knob + 1, Inset + Knob + 1, Knob, Knob);
  SelectObject(Mem, OldBrush);
  DeleteObject(Brush);
  SetStretchBltMode(DC, 4);
  StretchBlt(DC, L, T, W, H, Mem, 0, 0, W * 4, H * 4, $CC0020);
  SelectObject(Mem, OldPen);
  SelectObject(Mem, OldBmp);
  DeleteObject(Bmp);
  DeleteDC(Mem);
end;

procedure Paint(Wnd: Longword; Kind: Integer; Color: Longint);
var
  DC, OldFont: Longword;
  R, Own, Back: TRect;
  W, H, Y, Row, Len, Max, TrackW, TrackH: Integer;
  Face, Behind: Longint;
  Text: String;
  Focused: Boolean;
begin
  GetClientRect(Wnd, R);
  W := R.Right;
  H := R.Bottom;
  GetWindowRect(Wnd, Own);
  GetWindowRect(Stage.Handle, Back);
  Y := Own.Top - Back.Top;
  DC := GetDC(Wnd);
  for Row := 0 to H - 1 do
    Fill(DC, 0, Row, W, 1, Ground(Y + Row));
  Behind := Ground(Y + H div 2);
  // A ring only once the keyboard is used (UISF_HIDEFOCUS).
  Focused := (GetFocus = Wnd) and (SendMessage(Wnd, $129, 0, 0) and 1 = 0);
  SetLength(Text, 1024);
  SetLength(Text, GetWindowText(Wnd, Text, 1024));
  OldFont := SelectObject(DC, SendMessage(Wnd, $31, 0, 0));
  SetBkMode(DC, 1);
  SetTextColor(DC, Color);

  case Kind of
    kStage:
      if not Glyph.Visible then
        DrawLogo(DC);
    kText:
      // Centred, wrapped.
      DrawText(DC, Text, Length(Text), R, $811);
    kPrimary, kQuiet:
      begin
        if Kind = kPrimary then
        begin
          Face := Blue;
          if Hot = Wnd then Face := BlueHot;
        end else
        begin
          Face := Grey;
          if Hot = Wnd then Face := GreyHot;
        end;
        if Focused then
          Pill(DC, 0, 0, W, H, ScaleY(10), Face, Ink, Behind)
        else
          Pill(DC, 0, 0, W, H, ScaleY(10), Face, Face, Behind);
        if IsWindowEnabled(Wnd) then
          SetTextColor(DC, $FFFFFF)
        else
          SetTextColor(DC, Dim);
        DrawText(DC, Text, Length(Text), R, $825);
      end;
    kSwitch:
      // A grouped row: the label at the left of a card, an iOS switch at its right.
      begin
        if Focused then
          Pill(DC, 0, 0, W, H, ScaleY(10), Card, Ink, Behind)
        else
          Pill(DC, 0, 0, W, H, ScaleY(10), Card, Card, Behind);
        TrackW := ScaleX(44);
        TrackH := ScaleY(26);
        DrawSwitch(DC, W - TrackW - ScaleX(12), (H - TrackH) div 2, TrackW, TrackH,
          SendMessage(Wnd, $F0, 0, 0) = 1, Card);
        R.Left := ScaleX(14);
        R.Right := W - TrackW - ScaleX(20);
        // Left, centred upright.
        DrawText(DC, Text, Length(Text), R, $824);
      end;
    kBar:
      begin
        Pill(DC, 0, 0, W, H, H div 2, Grey, Grey, Behind);
        Max := SendMessage(Wnd, $407, 0, 0);
        if Max > 0 then
        begin
          Len := MulDiv(W, SendMessage(Wnd, $408, 0, 0), Max);
          if Len >= H then
            Pill(DC, 0, 0, Len, H, H div 2, Blue, Blue, Behind);
        end;
      end;
  end;
  SelectObject(DC, OldFont);
  ReleaseDC(Wnd, DC);
end;

function PaintedProc(Wnd, Msg: Longword; WParam, LParam: Longint; Id, Data: Longword): Longint;
begin
  if Data = kForm then
  begin
    // WM_CLOSE: the close button or Alt+F4, also while a click is still waiting.
    if Msg = $10 then
      Dismissed := True;
    Result := DefSubclassProc(Wnd, Msg, WParam, LParam);
  end else if Msg = $14 then
    Result := 1
  else if Msg = $F then
  begin
    Paint(Wnd, Data and $FF, Data shr 8);
    ValidateRect(Wnd, 0);
    Result := 0;
  end else
  begin
    // CM_MOUSEENTER and CM_MOUSELEAVE.
    if Msg = $B013 then Hot := Wnd;
    if Msg = $B014 then Hot := 0;
    Result := DefSubclassProc(Wnd, Msg, WParam, LParam);
    // Whatever changes how a control looks.
    case Msg of
      $7, $8, $A, $C, $F1, $F3, $F4, $100, $101, $128, $201, $202, $402, $B013, $B014:
        InvalidateRect(Wnd, 0, False);
    end;
  end;
end;

procedure Own(Control: TWinControl; Kind: Integer; Color: Longint);
var
  Count: Integer;
begin
  Count := GetArrayLength(Painted);
  SetArrayLength(Painted, Count + 1);
  Painted[Count] := Control.Handle;
  SetWindowSubclass(Control.Handle, PaintProc, 1, Kind + Color * 256);
end;

// The painting must end before the script does: a window destroyed later would
// call into nothing and crash.
procedure Unpaint;
var
  I: Integer;
begin
  for I := 0 to GetArrayLength(Painted) - 1 do
    RemoveWindowSubclass(Painted[I], PaintProc, 1);
  SetArrayLength(Painted, 0);
end;

procedure Place(Control: TControl; Left, Top, Width, Height: Integer);
begin
  Control.SetBounds(ScaleX(Left), ScaleY(Top), ScaleX(Width), ScaleY(Height));
end;

// Windows 11's font where there is one, Windows 10's otherwise.
function FontName(Wanted, Fallback: String): String;
begin
  if FontExists(Wanted) then
    Result := Wanted
  else
    Result := Fallback;
end;

function NewText(Top, Height, Size: Integer; Color: Longint): TNewStaticText;
begin
  Result := TNewStaticText.Create(Host);
  Result.AutoSize := False;
  Result.ShowAccelChar := False;
  Result.Parent := Stage;
  Result.Font.Name := FontName('Segoe UI Variable Text', 'Segoe UI');
  Result.Font.Size := Size;
  Place(Result, 30, Top, StageW - 60, Height);
  Own(Result, kText, Color);
end;

function NewButton(Top, Height, Kind: Integer): TNewButton;
begin
  Result := TNewButton.Create(Host);
  Result.Parent := Stage;
  Result.Font.Name := FontName('Segoe UI Variable Text Semibold', 'Segoe UI Semibold');
  Result.Font.Size := 10;
  Place(Result, ColumnLeft, Top, ColumnW, Height);
  Own(Result, Kind, Ink);
end;

// Builds the stage over Form. AppIcon is a file with the app's icon in it.
procedure BuildStage(Form: TSetupForm; AppIcon: String; Progress: TNewProgressBar);
var
  Id: Longword;
  Caption: Longint;
begin
  Host := Form;
  // Windows 11: the title bar in the colour of the top of the page
  // (DWMWA_CAPTION_COLOR). Older Windows keeps its dark one.
  Caption := Ground(0);
  DwmSetWindowAttribute(Form.Handle, 35, Caption, 4);
  PaintProc := CreateCallback(@PaintedProc);
  // Without a file, the logo loaded before stays.
  if AppIcon <> '' then
    PrivateExtractIcons(AppIcon, 0, 256, 256, Logo, Id, 1, 0);
  Stage := TPanel.Create(Host);
  Stage.Parent := Host;
  Stage.BevelOuter := bvNone;
  Stage.SetBounds(0, 0, ScaleX(StageW), ScaleY(StageH));

  Glyph := NewText(60, 60, 34, Amber);
  Glyph.Font.Name := 'Segoe MDL2 Assets';
  Glyph.Caption := #$E7BA;
  Glyph.Visible := False;
  Title := NewText(144, 40, 17, Ink);
  Title.Font.Name := FontName('Segoe UI Variable Display Semib', 'Segoe UI Semibold');
  Sub := NewText(186, 24, 9, Dim);
  Body := NewText(222, 66, 10, Ink);
  Note := NewText(288, 60, 9, Dim);

  Toggle := TNewCheckBox.Create(Host);
  // Hidden before it has a window: hiding it afterwards, before the form is
  // shown, does not take.
  Toggle.Visible := False;
  Toggle.Parent := Stage;
  Toggle.Font.Name := FontName('Segoe UI Variable Text', 'Segoe UI');
  Toggle.Font.Size := 10;
  Place(Toggle, ColumnLeft, 280, ColumnW, 48);
  Own(Toggle, kSwitch, Ink);

  Bar := Progress;
  if Bar <> nil then
  begin
    Bar.Parent := Stage;
    Place(Bar, ColumnLeft, 290, ColumnW, 6);
    Own(Bar, kBar, 0);
  end;

  Primary := NewButton(364, 40, kPrimary);
  Secondary := NewButton(414, 36, kQuiet);
  Own(Stage, kStage, 0);
  Stage.BringToFront;
end;

procedure SetText(Control: TNewStaticText; Text: String);
begin
  if Control.Caption <> Text then
    Control.Caption := Text;
  Control.Visible := Text <> '';
end;

// Shows one view. An empty text hides its control.
procedure ShowView(NewView: Integer; ATitle, ASub, ABody, ANote, APrimary, ASecondary: String);
begin
  View := NewView;
  Place(Title, 30, 144, StageW - 60, 40);
  Place(Sub, 30, 186, StageW - 60, 24);
  Place(Body, 30, 222, StageW - 60, 66);
  Place(Note, 40, 288, StageW - 80, 60);
  Place(Toggle, ColumnLeft, 280, ColumnW, 48);
  Glyph.Visible := View = vError;
  SetText(Title, ATitle);
  SetText(Sub, ASub);
  SetText(Body, ABody);
  SetText(Note, ANote);
  Toggle.Visible := False;
  if Bar <> nil then
    Bar.Visible := View = vProgress;
  Primary.Caption := APrimary;
  Primary.Visible := APrimary <> '';
  Primary.Default := Primary.Visible;
  Secondary.Caption := ASecondary;
  Secondary.Visible := ASecondary <> '';
  Secondary.Cancel := Secondary.Visible;
  // Escape closes a page that has one button only.
  Primary.Cancel := not Secondary.Visible;
  // RDW_INVALIDATE and RDW_ALLCHILDREN.
  RedrawWindow(Stage.Handle, 0, 0, $81);
  // Fails while the window is not up yet, which does no harm.
  try
    if Primary.Visible then
      Host.ActiveControl := Primary
    else if Secondary.Visible then
      Host.ActiveControl := Secondary;
  except
    Log('No focus yet');
  end;
end;

// Closing iNotch

// Whether Windows still holds the exe: a running program cannot be opened for
// writing (ERROR_SHARING_VIOLATION).
function Locked(FileName: String): Boolean;
var
  Handle: Longword;
begin
  Result := False;
  if (FileName = '') or not FileExists(FileName) then Exit;
  // GENERIC_WRITE, shared with everyone, OPEN_EXISTING.
  Handle := CreateFile(FileName, $40000000, 7, 0, 3, 0, 0);
  if Handle = $FFFFFFFF then
    Result := DLLGetLastError = 32
  else
    CloseHandle(Handle);
end;

// The mutex iNotch holds for as long as it runs. Exe, if given, must be free
// too: the hardware sampler (the same exe) ends a moment after the app.
function AppGone(Exe: String): Boolean;
begin
  Result := not CheckForMutexes('{#AppMutexName}') and not Locked(Exe);
end;

// Esc, or Enter on the quiet (Cancel) button. CloseApp's message loop does not
// turn keys into button clicks as Inno's own does, so they are read here.
function CancelKey(Msg: TPaintMsg): Boolean;
begin
  // VK_ESCAPE, also as WM_SYSKEYDOWN (no control has the focus then); VK_RETURN
  // only when newly pressed, not the repeat of the Enter that started the wait.
  Result := (((Msg.Msg = $100) or (Msg.Msg = $104)) and (Msg.WParam = 27)) or
    ((Msg.Msg = $100) and (Msg.WParam = 13) and (Msg.LParam and $40000000 = 0) and
    (Secondary <> nil) and (Msg.Wnd = Secondary.Handle));
end;

// Asks a running iNotch to quit, the way its own Quit does, so it saves what it
// has. It gets some time and is never killed. False too if the user cancelled.
function CloseApp(Exe: String): Boolean;
var
  Wnd: Longword;
  Msg: TPaintMsg;
  I: Integer;
  Asked: Boolean;
begin
  Result := AppGone(Exe);
  if Result then Exit;
  Asked := False;
  for I := 1 to QuitMs div 50 do
  begin
    // One that is still starting gets its window later. It is a message-only
    // window, which only FindWindowEx finds.
    Wnd := FindWindowEx(HWND_MESSAGE, 0, '{#WakeClass}', 0);
    if not Asked and (Wnd <> 0) then
    begin
      PostMessage(Wnd, WM_APP_QUIT, 0, 0);
      Asked := True;
    end;
    Sleep(50);
    Result := AppGone(Exe);
    // Read after looking, so a cancel made meanwhile is never missed.
    while PeekMessage(Msg, 0, 0, 0, 1) do
    begin
      if CancelKey(Msg) then
        Cancelled := True;
      TranslateMessage(Msg);
      DispatchMessage(Msg);
    end;
    if Cancelled or Dismissed then
    begin
      Result := False;
      Break;
    end;
    if Result then Break;
  end;
end;

// Setup

function AlreadyInstalled: Boolean;
begin
  Result := FileExists(AddBackslash(WizardDirValue) + 'inotch.exe');
end;

procedure ShowProgress(Status: String);
var
  Heading: String;
begin
  if AlreadyInstalled then
    Heading := 'Updating iNotch'
  else
    Heading := 'Installing iNotch';
  ShowView(vProgress, Heading, Status, '', '', '', '');
  UpdateWindow(Stage.Handle);
end;

procedure PrimaryClick(Sender: TObject);
begin
  if View = vMain then
  begin
    WizardForm.TasksList.Checked[0] := Toggle.Checked;
    WizardForm.NextButton.OnClick(WizardForm.NextButton);
  end else if View = vDone then
    WizardForm.NextButton.OnClick(WizardForm.NextButton)
  else if (View = vError) or (View = vStill) then
  begin
    // Back to the first page and on again.
    WizardForm.BackButton.OnClick(WizardForm.BackButton);
    WizardForm.NextButton.OnClick(WizardForm.NextButton);
  end;
end;

procedure SecondaryClick(Sender: TObject);
begin
  if View = vDone then
  begin
    // Without starting iNotch.
    if WizardForm.RunList.Items.Count > 0 then
      WizardForm.RunList.Checked[0] := False;
    WizardForm.NextButton.OnClick(WizardForm.NextButton);
  end else
    WizardForm.Close;
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  Confirm := False;
  // Closed while waiting for iNotch: the wait ends, and its page says so.
  if Busy then
  begin
    Cancelled := True;
    Cancel := False;
  end;
end;

// Inno's buttons stay, out of sight: ours click them.
procedure Banish(Button: TNewButton);
begin
  Button.Left := -ScaleX(2000);
  Button.TabStop := False;
  Button.Default := False;
  Button.Cancel := False;
end;

// A silent run shows no page: with an iNotch that stays open it just ends.
function InitializeSetup: Boolean;
begin
  Result := True;
  if WizardSilent then
    Result := CloseApp('');
end;

procedure InitializeWizard;
begin
  WizardForm.ClientWidth := ScaleX(StageW);
  WizardForm.ClientHeight := ScaleY(StageH);
  WizardForm.Position := poScreenCenter;
  WizardForm.OuterNotebook.Visible := False;
  WizardForm.Bevel.Visible := False;

  ExtractTemporaryFile('inotch.ico');
  BuildStage(WizardForm, ExpandConstant('{tmp}\inotch.ico'), WizardForm.ProgressGauge);
  Primary.OnClick := @PrimaryClick;
  Secondary.OnClick := @SecondaryClick;
  // While Setup prepares, Inno ignores the close button and Alt+F4 itself, so
  // they are watched for here.
  Own(WizardForm, kForm, 0);
end;

procedure CurPageChanged(CurPageID: Integer);
var
  Action: String;
begin
  Banish(WizardForm.BackButton);
  Banish(WizardForm.NextButton);
  Banish(WizardForm.CancelButton);
  if CurPageID = wpSelectTasks then
  begin
    if AlreadyInstalled then
      Action := 'Update'
    else
      Action := 'Install';
    ShowView(vMain, 'iNotch', 'Version {#AppVersion}', 'A MacBook-style notch for Windows.', '', Action, 'Cancel');
    Toggle.Caption := 'Create a desktop shortcut';
    Toggle.Checked := WizardForm.TasksList.Checked[0];
    Toggle.Visible := True;
  end else if CurPageID = wpInstalling then
    ShowProgress('Copying files…')
  else if CurPageID = wpFinished then
    ShowView(vDone, 'iNotch is ready', 'Version {#AppVersion}', 'It sits at the top centre of your screen.', '',
      'Open iNotch', 'Close');
  Stage.BringToFront;
end;

procedure DeinitializeSetup;
begin
  Unpaint;
end;

// Why the install folder cannot be written, or ''.
function FolderProblem(Folder: String): String;
var
  Probe: String;
  Existed: Boolean;
begin
  Result := '';
  Probe := AddBackslash(Folder) + 'setup-probe.tmp';
  Existed := DirExists(Folder);
  if not ForceDirectories(Folder) or not SaveStringToFile(Probe, '', False) then
    Result := 'The install folder could not be written.'
  else
    DeleteFile(Probe);
  // Left for Setup to create, so that uninstalling removes it again.
  if not Existed then
    RemoveDir(Folder);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Folder, Exe, Shown: String;
  Closed: Boolean;
begin
  Result := '';
  Cancelled := False;
  Dismissed := False;
  Folder := ExpandConstant('{app}');
  Exe := AddBackslash(Folder) + 'inotch.exe';
  if not AppGone(Exe) then
  begin
    ShowProgress('Closing iNotch…');
    Busy := True;
    Closed := CloseApp(Exe);
    Busy := False;
    if Cancelled or Dismissed then
    begin
      Result := 'The installation was cancelled.';
      ShowView(vError, 'iNotch was not installed', '', Result, '', 'Try again', 'Close');
    end else if not Closed then
    begin
      Result := 'Quit iNotch from its panel or its tray icon, then try again.';
      ShowView(vStill, 'iNotch is still open', '', Result, '', 'Try again', 'Cancel');
    end;
  end;
  if Result = '' then
  begin
    Result := FolderProblem(Folder);
    if Result <> '' then
    begin
      Shown := Folder;
      // Short enough to fit on the page.
      StringChangeEx(Shown, ExpandConstant('{localappdata}'), '%LOCALAPPDATA%', True);
      ShowView(vError, 'iNotch could not be installed', '', Result, Shown, 'Try again', 'Close');
      // Also what /LOG records.
      Result := Result + #13#10 + Folder;
    end;
  end;
end;

// Uninstall

// /INOTCHUI is an internal switch: our uninstall page passes it, with /SILENT,
// to the second run it starts, carrying what the user just chose on that page:
// 'keep' or 'delete'. An ordinary silent run has no such switch and never
// deletes data, and /VERYSILENT ignores it.
function Chosen: String;
begin
  if Pos('/VERYSILENT', Uppercase(GetCmdTail)) > 0 then
    Result := ''
  else
    Result := Lowercase(ExpandConstant('{param:INOTCHUI|}'));
end;

// Removes one of the API keys (src\ask.rs). One that was never stored is fine.
function DeleteKey(Target: String): Boolean;
begin
#ifdef TestBuild
  // A test copy never touches Credential Manager.
  Result := True;
#else
  // CRED_TYPE_GENERIC; 1168 is ERROR_NOT_FOUND.
  Result := CredDelete(Target, 1, 0);
  if not Result then
    Result := DLLGetLastError = 1168;
#endif
end;

procedure Add(Line: String);
begin
  if NotDeleted <> '' then
    NotDeleted := NotDeleted + #13#10;
  NotDeleted := NotDeleted + Line;
end;

// Deletes Folder. A junction or symbolic link inside it, or Folder itself being
// one, is removed as a link: DelTree never goes through it. Shown names the
// folder on the last page.
procedure DeleteFolder(Folder, Shown: String);
var
  Attributes: Longword;
  Link: Boolean;
begin
  Attributes := GetFileAttributes(Folder);
  // FILE_ATTRIBUTE_REPARSE_POINT; $FFFFFFFF means there is nothing there.
  Link := (Attributes <> $FFFFFFFF) and (Attributes and $400 <> 0);
  DelTree(Folder, True, True, True);
  if DirExists(Folder) then
    Add('Some of your data could not be deleted. It is in ' + Shown + '.')
  else if Link then
    Add(Shown + ' was a link. The files it led to were kept.');
end;

// Where iNotch writes copied files, unencrypted, to put them back on the
// clipboard (restore_dir in src\clips.rs), or '' if that cannot be told.
function RestoreDir: String;
begin
#ifdef TestBuild
  Result := ExpandConstant('{#TestTemp}');
#else
  // As Windows picks the temporary folder: TMP, then TEMP.
  Result := GetEnv('TMP');
  if Result = '' then
    Result := GetEnv('TEMP');
  if Result <> '' then
    Result := AddBackslash(Result) + 'iNotch';
#endif
end;

// The data folders and the API keys; NotDeleted says what would not go.
procedure DeleteData;
var
  Keys: Boolean;
begin
  NotDeleted := '';
  DeleteFolder(ExpandConstant('{#DataDir}'), '%APPDATA%\iNotch');
  if RestoreDir <> '' then
    DeleteFolder(RestoreDir, '%TEMP%\iNotch');
  Keys := DeleteKey('iNotch/OpenRouter');
  Keys := DeleteKey('iNotch/OpenAI') and Keys;
  Keys := DeleteKey('iNotch/Anthropic') and Keys;
  Keys := DeleteKey('iNotch/Custom') and Keys;
  if not Keys then
    Add('Some API keys are still in Credential Manager.');
  if NotDeleted <> '' then
    Log(NotDeleted);
end;

procedure AskPrimaryClick(Sender: TObject);
begin
  Primary.Enabled := False;
  // A disabled button gets no keys: Cancel takes them for the wait.
  Host.ActiveControl := Secondary;
  Confirmed := CloseApp(ExpandConstant('{app}\inotch.exe'));
  // Before ShowView, which gives it the focus back.
  Primary.Enabled := True;
  // Cancelled or closed while waiting: nothing is removed.
  if Dismissed or Cancelled then
  begin
    Confirmed := False;
    Host.Close;
  end else if Confirmed then
    Host.Close
  else
  begin
    ShowView(vStill, 'iNotch is still open', '', 'Quit iNotch from its panel or its tray icon, then try again.', '',
      'Try again', 'Cancel');
    Toggle.Visible := True;
  end;
end;

procedure AskSecondaryClick(Sender: TObject);
begin
  // Close on a modal form sends no WM_CLOSE: a wait under way must still see it.
  Dismissed := True;
  Host.Close;
end;

function NewForm: TSetupForm;
begin
  Result := CreateCustomForm(ScaleX(StageW), ScaleY(StageH), True, True);
  Result.Caption := '{#AppName}';
  // CreateCustomForm enlarges the sizes it is given once more.
  Result.ClientWidth := ScaleX(StageW);
  Result.ClientHeight := ScaleY(StageH);
  Result.Position := poScreenCenter;
end;

// Windows Settings starts unins000.exe plainly. Our page asks, then starts it
// again silently, so no stock question or message appears; /INOTCHUI marks that
// second run.
function InitializeUninstall: Boolean;
var
  Form: TSetupForm;
  Params: String;
  Code: Integer;
begin
  Result := True;
  if UninstallSilent then
  begin
    // Never around a running iNotch: then nothing is removed.
    Result := CloseApp(ExpandConstant('{app}\inotch.exe'));
    Exit;
  end;
  Form := NewForm;
  try
    BuildStage(Form, ExpandConstant('{app}\inotch.ico'), nil);
    Primary.OnClick := @AskPrimaryClick;
    Secondary.OnClick := @AskSecondaryClick;
    Own(Form, kForm, 0);
    ShowView(vMain, 'Uninstall iNotch?', '', '',
      'Settings, notes, to-dos, alarms, clipboard history, saved chat and the AI API keys iNotch stored. ' +
      'Deleting them cannot be undone.', 'Uninstall', 'Cancel');
    Toggle.Caption := 'Also delete my iNotch data';
    Toggle.Visible := True;
    Place(Toggle, ColumnLeft, 222, ColumnW, 48);
    Place(Note, 60, 282, ColumnW, 66);
    Form.ActiveControl := Primary;
    Result := False;
    Form.ShowModal;
    if Confirmed then
    begin
      Params := '/SILENT /SUPPRESSMSGBOXES /NORESTART /INOTCHUI=';
      if Toggle.Checked then
        Params := Params + 'delete'
      else
        Params := Params + 'keep';
      AllowSetForegroundWindow($FFFFFFFF);
      // If it cannot start again, Inno's own way still works.
      Result := not Exec(ExpandConstant('{uninstallexe}'), Params, '', SW_SHOWNORMAL, ewNoWait, Code);
    end;
  finally
    Unpaint;
    Stage := nil;
    Form.Free;
  end;
end;

// The window of the silent run; /VERYSILENT never shows it.
procedure InitializeUninstallProgressForm;
begin
  UninstallProgressForm.Caption := '{#AppName}';
  UninstallProgressForm.ClientWidth := ScaleX(StageW);
  UninstallProgressForm.ClientHeight := ScaleY(StageH);
  UninstallProgressForm.Position := poScreenCenter;
  UninstallProgressForm.OuterNotebook.Visible := False;
  UninstallProgressForm.CancelButton.Visible := False;
  BuildStage(UninstallProgressForm, ExpandConstant('{app}\inotch.ico'), UninstallProgressForm.ProgressBar);
  ShowView(vProgress, 'Removing iNotch', '', '', '', '', '');
end;

procedure ShowRemoved(Deleted: Boolean);
var
  Form: TSetupForm;
  Data: String;
begin
  if not Deleted then
    Data := 'Your iNotch data was kept.'
  else if NotDeleted <> '' then
    Data := NotDeleted
  else
    Data := 'Your iNotch data was deleted.';
  // The progress window is gone by now, and its controls with it.
  Unpaint;
  Form := NewForm;
  try
    // The icon file is gone by now: the logo is the one loaded before.
    BuildStage(Form, '', nil);
    Primary.OnClick := @AskSecondaryClick;
    ShowView(vDone, 'iNotch was removed', '', Data, '', 'Close', '');
    Form.ActiveControl := Primary;
    Form.ShowModal;
  finally
    Unpaint;
    Stage := nil;
    Form.Free;
  end;
end;

procedure DeinitializeUninstall;
begin
  Unpaint;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataToo: Boolean;
begin
  DataToo := Chosen = 'delete';
  if (CurUninstallStep = usPostUninstall) and DataToo then
    DeleteData
  else if (CurUninstallStep = usDone) and (Chosen <> '') then
    ShowRemoved(DataToo);
end;
