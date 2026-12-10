//! Windows 콘솔 Ctrl+C 처리. helper가 자식 `claude`를 기다리는 동안 Ctrl+C로 먼저 끝나지 않게 한다.

/// 이 프로세스가 콘솔 Ctrl+C를 무시하게 한다. 자식을 띄운 뒤에 부른다(이 설정은 뒤에 만드는 자식에
/// 물려진다). 실패하면 기록만 남긴다. 그때는 Ctrl+C에 helper도 끝나고 자식은 그대로 돈다.
#[allow(unsafe_code)] // 이 함수만 Win32 FFI를 쓴다. 나머지 crate는 unsafe 금지를 유지한다.
pub(crate) fn ignore_ctrl_c() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    // SAFETY: 처리기 없이(None) TRUE를 넘기면 이 프로세스의 Ctrl+C 무시 표지만 켠다. 포인터를 넘기지 않는다.
    let ok = unsafe { SetConsoleCtrlHandler(None, 1) };
    if ok == 0 {
        tracing::warn!(
            "could not ignore Ctrl+C: {}",
            std::io::Error::last_os_error()
        );
    }
}
