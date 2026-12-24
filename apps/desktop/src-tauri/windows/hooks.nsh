; meshlink 桌面端的 NSIS 安装/卸载钩子。
;
; 职责：把「开机自启」交给 **Windows 服务**（meshlinkd），并管好**升级 / 重装**。
;
; 为什么是服务、不是计划任务（2026-11-24 真机踩坑）：
;   `schtasks /Create /TR "C:\Program Files\...\meshlinkd.exe run"` 会把**带空格的路径拆开**
;   （/TR 里的引号被吃掉）→ 任务能建成功、永远启动失败，
;   界面只显示「守护进程在 5 秒内没有起来」，看不出真实原因。
;   服务的 ImagePath 由守护进程自己拼并加引号，没有这个问题。
;
; 服务以 **LocalSystem** 身份跑 → 建虚拟网卡、加路由、改防火墙都不需要提权；
; 桌面端不权，只通过本机 API（127.0.0.1:47832）跟它说话。
;
; 升级 / 重装的顺序（**不能反**）：
;   1) 装之前：停服务（正在运行的服务占着 meshlinkd.exe，装不进去）；
;   2) 装文件；
;   3) 装之后：重装服务（守护进程自己会「停 → 删 → 按新路径重建」）并启动。
;   这样服务指向的永远是当前安装目录里的二进制，开机自启也不会失效。
;
; 路径要和 `tauri.conf.json` 的 `bundle.resources` 对得上：
;   `resources/meshlinkd.exe` → `$INSTDIR\resources\meshlinkd.exe`

!define MESHLINKD_SERVICE "meshlinkd"
!define MESHLINKD_TASK_NAME "meshlinkd"
!define MESHLINKD_FW_RULE "meshlink meshlinkd UDP 入站放行"

; 放行入站 UDP（按程序）。
;
; **为什么要在这里做**：打洞全靠**入站** UDP —— 对端的探测包是凭空打进来的，
; 不属于任何出站流量的回包，Windows 防火墙默认「入站阻止」。
; 不放行的话对端一个探测包都收不到 → 打不通直连 → 链路永远停在中继（延迟高）。
;
; 安装包是**管理员权限**跑的，在这里放行最可靠（守护进程是 LocalSystem，
; 也能自己加，但那是后台的）。
;
; **参数写法**：值里有空格时用双引号包住整个 `key=value`
; （这是人手敲 netsh 时的写法，netsh 认；守护进程那边不能这么写，
;  因为 Rust 的 Command::args 会把引号转义成 \"）。
!macro MESHLINK_FIREWALL_ADD
  nsExec::ExecToLog 'netsh advfirewall firewall add rule name="${MESHLINKD_FW_RULE}" dir=in action=allow program="$INSTDIR\resources\meshlinkd.exe" protocol=UDP localport=any enable=yes profile=any'
!macroend

; 删掉放行规则（卸载时；按程序路径删，不影响别的路径的同名规则）。
!macro MESHLINK_FIREWALL_REMOVE
  nsExec::ExecToLog 'netsh advfirewall firewall delete rule name="${MESHLINKD_FW_RULE}" program="$INSTDIR\resources\meshlinkd.exe"'
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; 升级 / 重装：正在运行的服务占着文件（装不进去），先停掉。
  ;
  ; **三样都要停**：计划任务（老版本）、服务、还活着的 meshlinkd 进程。
  ; 最后那个最关键：服务没装上、或者上次装歪了进程还在跑时，
  ; 文件被占着 → 新二进制装不进去 → 表面上「装好了」，跑的还是老程序
  ; （最难查的一类问题：功能看着像没更新）。
  DetailPrint "停止服务 ${MESHLINKD_SERVICE} ..."
  ExecWait '"$SYSDIR\schtasks.exe" /End /TN "${MESHLINKD_TASK_NAME}"' $0
  ExecWait '"$SYSDIR\sc.exe" stop ${MESHLINKD_SERVICE}' $0
  ; **等它自己停**：直接 taskkill 的话，SCM 记的是「意外停止」（事件 7034）
  ; → 触发服务配的「失败自动重启」→ 它自己又起来了 → 文件被占着，
  ; 新版本装不进去 → 表面上「装好了」，跑的还是老程序。
  Sleep 3000
  ; 兜底：还有残留进程就强杀（这时服务已经是停的，不会再触发重启）。
  ExecWait '"$SYSDIR\taskkill.exe" /F /IM meshlinkd.exe' $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; 删掉老版本的计划任务（如果有）：服务已经接管开机自启了。
  ExecWait '"$SYSDIR\schtasks.exe" /Delete /TN "${MESHLINKD_TASK_NAME}" /F' $0

  ; 放行入站 UDP（打洞靠它；不放行就只能走中继，延迟高）。
  ; 幂等：规则名固定，重复安装不会堆出一堆重复规则。
  !insertmacro MESHLINK_FIREWALL_ADD

  ; 装服务 + 启动（守护进程自己会「停 → 删 → 按当前路径重建」，所以升级也幂等）。
  DetailPrint "安装服务 ${MESHLINKD_SERVICE} ..."
  IfFileExists "$INSTDIR\resources\meshlinkd.exe" 0 meshlink_no_daemon
    ExecWait '"$INSTDIR\resources\meshlinkd.exe" service install' $0
    ${If} $0 != 0
      DetailPrint "安装服务失败（退出码 $0）；可稍后手动执行："
      DetailPrint "  $INSTDIR\resources\meshlinkd.exe service install"
    ${Else}
      DetailPrint "服务 ${MESHLINKD_SERVICE} 已安装并启动（开机自启）。"
    ${EndIf}
    IfFileExists "$INSTDIR\resources\wintun.dll" 0 meshlink_no_wintun
    Goto meshlink_task_done
  meshlink_no_daemon:
    DetailPrint "安装目录里没有 resources\meshlinkd.exe：服务没装上，组网不可用。"
    DetailPrint "多半是打包时没跑 prepare-resources.mjs（pnpm build 会自动跑）。"
    Goto meshlink_task_done
  meshlink_no_wintun:
    DetailPrint "安装目录里没有 resources\wintun.dll：守护进程可能建不出虚拟网卡。"
  meshlink_task_done:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; 先停服务，再删服务（顺序反了的话，服务还活着却没了任务/服务，下次开机不会自启）。
  ExecWait '"$SYSDIR\schtasks.exe" /End /TN "${MESHLINKD_TASK_NAME}"' $0
  ExecWait '"$SYSDIR\schtasks.exe" /Delete /TN "${MESHLINKD_TASK_NAME}" /F' $0
  ; 收掉放行规则（按程序路径删，别影响别的路径的同名规则）。
  !insertmacro MESHLINK_FIREWALL_REMOVE
  ; 删掉「开机自启」的注册表条目（**桌面端 GUI 自启**，官方插件写的）。
  ; 值名 = 自启条目名（Rust 侧 autostart::APP_NAME = "MeshLink"）。
  ;
  ; 不删的话：卸载后系统里还留着一条指向已删 exe 的自启项。
  ; HKCU 是普通用户写的那份（桌面端不是管理员）；HKLM 是管理员写的那份。
  ; 删不存在的值是空操作，重复卸载不会出错。
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink"
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Run" "MeshLink"
  ; 任务管理器「启动应用」里的那条记录（插件 enable 时会写）。
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "MeshLink"
  DeleteRegValue HKLM "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "MeshLink"
  IfFileExists "$INSTDIR\resources\meshlinkd.exe" 0 meshlink_uninstall_no_daemon
    ExecWait '"$INSTDIR\resources\meshlinkd.exe" service uninstall' $0
    Goto meshlink_uninstall_done
  meshlink_uninstall_no_daemon:
    ExecWait '"$SYSDIR\sc.exe" stop ${MESHLINKD_SERVICE}' $0
    ExecWait '"$SYSDIR\sc.exe" delete ${MESHLINKD_SERVICE}' $0
  meshlink_uninstall_done:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
!macroend
