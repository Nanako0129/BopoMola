#include "pch.h"
#include "main_window.h"
#include "../resource.h"

#include <chrono>
#include <shobjidl.h>

namespace sj {

namespace mux = winrt::Microsoft::UI::Xaml;
namespace muxa = winrt::Microsoft::UI::Xaml::Automation;
namespace muxap = winrt::Microsoft::UI::Xaml::Automation::Peers;
namespace muxc = winrt::Microsoft::UI::Xaml::Controls;
namespace muxcp = winrt::Microsoft::UI::Xaml::Controls::Primitives;
namespace muxm = winrt::Microsoft::UI::Xaml::Media;
namespace muxmi = winrt::Microsoft::UI::Xaml::Media::Imaging;
namespace muxd = winrt::Microsoft::UI::Dispatching;
namespace muxw = winrt::Microsoft::UI::Windowing;
namespace mut = winrt::Microsoft::UI::Text;

namespace {

constexpr UINT_PTR kMinSizeSubclassId = 1;
constexpr std::wstring_view kFollow = L"跟隨按鍵習慣";
constexpr wchar_t const* kMarksRefused = L"微軟注音按鍵習慣下，「用 Ctrl 打全形標點」和「按 ` 時」的「下一個鍵打全形」至少要留一個，不然有些常用標點會沒有對應的按鍵。";
constexpr int kDefaultWidthDip = 900;
constexpr int kDefaultHeightDip = 640;
constexpr int kMinWidthDip = 720;
constexpr int kMinHeightDip = 520;

constexpr int kMemoryPage = 3;
constexpr int kAboutPage = 5;
// The page behind 管理… on kMemoryPage: not in the menu, which stays on 選字記憶.
constexpr int kUserWordsPage = 6;
// The page behind 詞彙排序查詢… on kMemoryPage, in the same way.
constexpr int kInspectPage = 7;
constexpr int kCloseWindow = -1;
// How many words of a reading are shown at first. Some readings have hundreds, and a page builds all it has.
constexpr uint32_t kInspectRowsAtFirst = 30;
// So that a word with many labels stays within the page.
constexpr size_t kInspectLabelsInALine = 4;
constexpr wchar_t const* kInspectHint = L"查詢詞或注音";
constexpr wchar_t const* kInspectKeysHint = L"直接用注音鍵打注音";
// How long 詞 has to stay the same before its reading is looked up, so that not every word on the way is asked about.
constexpr std::chrono::milliseconds kReadingFillWait{180};

// Closed preset table matching windows/proto/src/settings.rs UPDATE_CHECK_INTERVAL_PRESETS.
constexpr std::array<uint32_t, 6> kUpdateIntervalPresets{3600u, 21600u, 86400u, 259200u, 604800u, 2592000u};

int UpdateIntervalIndex(uint32_t secs) noexcept {
    for (size_t i = 0; i < kUpdateIntervalPresets.size(); ++i) {
        if (kUpdateIntervalPresets[i] == secs) {
            return static_cast<int>(i);
        }
    }
    return 2; // 86400 (daily default)
}
// Eight rows. Without a height of its own the list would be as high as all its rows, because the page scrolls, and build every one of them (up to 5,000).
constexpr double kUserWordsListHeight = 320.0;
// The children are the word, its reading, and the place of the button (FillUserWordsRow). The first column has room for the eight characters of a word.
constexpr wchar_t const* kUserWordsRowTemplate =
    LR"(<DataTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation">
  <Grid ColumnSpacing="16">
    <Grid.ColumnDefinitions>
      <ColumnDefinition Width="Auto" MinWidth="116"/>
      <ColumnDefinition Width="*"/>
      <ColumnDefinition Width="Auto"/>
    </Grid.ColumnDefinitions>
    <TextBlock Grid.Column="0" VerticalAlignment="Center" FontSize="14" FontFamily="Segoe UI Variable Text, Microsoft JhengHei UI"/>
    <TextBlock Grid.Column="1" VerticalAlignment="Center" FontSize="12" FontFamily="Segoe UI Variable Text, Microsoft JhengHei UI"
               TextWrapping="Wrap" Foreground="{ThemeResource TextFillColorSecondaryBrush}"/>
    <Border Grid.Column="2" VerticalAlignment="Center" Margin="0,4,0,4"/>
  </Grid>
</DataTemplate>)";

struct SyncGuard {
    bool& flag;
    bool prev;
    explicit SyncGuard(bool& f) noexcept : flag(f), prev(f) { flag = true; }
    ~SyncGuard() noexcept { flag = prev; }
    SyncGuard(SyncGuard const&) = delete;
    SyncGuard& operator=(SyncGuard const&) = delete;
};

muxm::FontFamily FontDisplay() {
    return muxm::FontFamily(L"Segoe UI Variable Display, Microsoft JhengHei UI");
}

muxm::FontFamily FontText() {
    return muxm::FontFamily(L"Segoe UI Variable Text, Microsoft JhengHei UI");
}

muxm::FontFamily FontMono() {
    return muxm::FontFamily(L"Consolas, Microsoft JhengHei UI");
}

muxm::Brush ThemeBrush(wchar_t const* key) {
    auto res = mux::Application::Current().Resources();
    if (auto obj = res.TryLookup(winrt::box_value(key))) {
        return obj.try_as<muxm::Brush>();
    }
    return nullptr;
}

void TryApplyAccentButtonStyle(muxc::Button const& btn) {
    auto res = mux::Application::Current().Resources();
    if (auto obj = res.TryLookup(winrt::box_value(L"AccentButtonStyle"))) {
        if (auto st = obj.try_as<mux::Style>()) {
            btn.Style(st);
        }
    }
}

// Shows a text that comes and goes by itself, and has a screen reader say it. Nothing when it is the one that is there.
void SayText(muxc::TextBlock const& tb, winrt::hstring const& text) {
    if (tb.Text() == text) {
        return;
    }
    tb.Text(text);
    tb.Visibility(text.empty() ? mux::Visibility::Collapsed : mux::Visibility::Visible);
    if (!text.empty()) {
        if (auto peer = muxap::FrameworkElementAutomationPeer::CreatePeerForElement(tb)) {
            peer.RaiseAutomationEvent(muxap::AutomationEvents::LiveRegionChanged);
        }
    }
}

// What a file dialog came to.
enum class Picked { File, Cancelled, NoDialog, NoFile };

struct CoTaskPath {
    PWSTR p = nullptr;
    CoTaskPath() = default;
    ~CoTaskPath() { CoTaskMemFree(p); }
    CoTaskPath(CoTaskPath const&) = delete;
    CoTaskPath& operator=(CoTaskPath const&) = delete;
};

// Has the user pick one file. The window may be closed by the time it returns.
Picked PickFile(HWND owner, wchar_t const* title, COMDLG_FILTERSPEC const* filters, UINT filterCount, CoTaskPath& path) {
    winrt::com_ptr<IFileOpenDialog> dlg;
    if (FAILED(CoCreateInstance(__uuidof(FileOpenDialog), nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(dlg.put())))) {
        return Picked::NoDialog;
    }
    FILEOPENDIALOGOPTIONS opts = 0;
    if (FAILED(dlg->GetOptions(&opts))) {
        return Picked::NoDialog;
    }
    // SEC-03: file-system items only, no shortcut resolution (a .lnk to a UNC path must never trigger SMB authentication).
    if (FAILED(dlg->SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_DONTADDTORECENT |
                               FOS_NODEREFERENCELINKS | FOS_NOCHANGEDIR))) {
        return Picked::NoDialog;
    }
    dlg->SetFileTypes(filterCount, filters);
    dlg->SetTitle(title);
    const HRESULT shown = dlg->Show(owner);
    if (shown == HRESULT_FROM_WIN32(ERROR_CANCELLED)) {
        return Picked::Cancelled;
    }
    if (FAILED(shown)) {
        return Picked::NoDialog;
    }
    winrt::com_ptr<IShellItem> item;
    if (FAILED(dlg->GetResult(item.put())) || !item) {
        return Picked::NoFile;
    }
    if (FAILED(item->GetDisplayName(SIGDN_FILESYSPATH, &path.p)) || !path.p) {
        return Picked::NoFile;
    }
    return Picked::File;
}

muxm::ImageSource CreateIconBitmap(HINSTANCE hInst, int sizePx) {
    HICON hIcon = static_cast<HICON>(LoadImageW(
        hInst,
        MAKEINTRESOURCEW(IDI_APPICON),
        IMAGE_ICON,
        sizePx,
        sizePx,
        LR_DEFAULTCOLOR));
    if (!hIcon) {
        return nullptr;
    }

    BITMAPINFO bmi{};
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = sizePx;
    bmi.bmiHeader.biHeight = -sizePx; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    HDC hdcScreen = GetDC(nullptr);
    HDC hdcMem = CreateCompatibleDC(hdcScreen);
    void* bits = nullptr;
    HBITMAP hDib = CreateDIBSection(hdcScreen, &bmi, DIB_RGB_COLORS, &bits, nullptr, 0);

    muxmi::WriteableBitmap wb{nullptr};
    if (hdcMem && hDib && bits) {
        const size_t byteCount = static_cast<size_t>(sizePx) * static_cast<size_t>(sizePx) * 4u;
        std::memset(bits, 0, byteCount);
        HGDIOBJ oldBmp = SelectObject(hdcMem, hDib);
        DrawIconEx(hdcMem, 0, 0, hIcon, sizePx, sizePx, 0, nullptr, DI_NORMAL);
        SelectObject(hdcMem, oldBmp);

        wb = muxmi::WriteableBitmap(sizePx, sizePx);
        auto buf = wb.PixelBuffer();
        if (buf && buf.Length() >= byteCount) {
            std::memcpy(buf.data(), bits, byteCount);
            wb.Invalidate();
        }
    }

    if (hDib) DeleteObject(hDib);
    if (hdcMem) DeleteDC(hdcMem);
    if (hdcScreen) ReleaseDC(nullptr, hdcScreen);
    DestroyIcon(hIcon);
    return wb;
}

winrt::hstring FormatUpdateStatusText(UpdateState const& u, bool checking) {
    if (checking) {
        return L"更新狀態：正在檢查更新…";
    }
    if (!u.status_text.empty()) {
        return json::Utf8ToHstring(u.status_text);
    }
    if (u.status == "up_to_date") {
        return L"更新狀態：目前已是最新版本。";
    }
    if (u.status == "available" && u.has_available_version) {
        return winrt::hstring(
            L"更新狀態：有新版本可用（" +
            std::to_wstring(u.avail_major) + L"." +
            std::to_wstring(u.avail_minor) + L"." +
            std::to_wstring(u.avail_patch) + L"）。");
    }
    if (u.status == "error") {
        return L"更新狀態：檢查更新失敗，請稍後再試。";
    }
    return L"更新狀態：尚未檢查更新。";
}

} // namespace

std::shared_ptr<MainWindow> MainWindow::Create(HINSTANCE hInstance) {
    auto self = std::shared_ptr<MainWindow>(new MainWindow(hInstance));
    self->Initialize();
    return self;
}

MainWindow::MainWindow(HINSTANCE hInstance)
    : m_hInstance(hInstance),
      m_dispatcher(muxd::DispatcherQueue::GetForCurrentThread()),
      m_state(LoadInitialState()),
      m_userWords(sj_user_words_new()),
      m_inspect(sj_inspect_new()),
      m_readingFill(sj_reading_fill_new()),
      m_imePause(sj_ime_pause_new()) {}

MainWindow::~MainWindow() {
    m_pendingInAppUpdate = false;
    if (m_updatePollTimer) {
        m_updatePollTimer.Stop();
        m_updatePollTimer = nullptr;
    }
    if (m_readingFillTimer) {
        m_readingFillTimer.Stop();
        m_readingFillTimer = nullptr;
    }
    if (m_updatingInApp) {
        sj_settings_cancel_in_app_update();
        m_updatingInApp = false;
    }
    if (m_hwnd && m_subclassed) {
        RemoveWindowSubclass(m_hwnd, &MainWindow::SubclassProc, kMinSizeSubclassId);
        m_subclassed = false;
    }
}

LRESULT CALLBACK MainWindow::SubclassProc(
    HWND hwnd,
    UINT msg,
    WPARAM wParam,
    LPARAM lParam,
    UINT_PTR uIdSubclass,
    DWORD_PTR dwRefData) {
    auto* self = reinterpret_cast<MainWindow*>(dwRefData);
    if (self && self->m_updateNowMsg != 0 && msg == self->m_updateNowMsg) {
        if (self->m_dispatcher) {
            auto weak = self->weak_from_this();
            self->m_dispatcher.TryEnqueue([weak]() {
                if (auto s = weak.lock()) {
                    s->HandleUpdateNowTrigger();
                }
            });
        }
        return 0;
    }
    if (msg == WM_GETMINMAXINFO) {
        auto* mmi = reinterpret_cast<MINMAXINFO*>(lParam);
        const UINT dpi = GetDpiForWindow(hwnd);
        const int scale = static_cast<int>(dpi ? dpi : 96);
        mmi->ptMinTrackSize.x = MulDiv(kMinWidthDip, scale, 96);
        mmi->ptMinTrackSize.y = MulDiv(kMinHeightDip, scale, 96);
        return 0;
    }
    if (msg == WM_NCDESTROY) {
        RemoveWindowSubclass(hwnd, &MainWindow::SubclassProc, uIdSubclass);
    }
    return DefSubclassProc(hwnd, msg, wParam, lParam);
}

void MainWindow::Initialize() {
    m_window = mux::Window();
    const winrt::hstring title = json::Utf8ToHstring(sj_settings_window_title());
    m_window.Title(title);
    m_window.SystemBackdrop(muxm::MicaBackdrop{});
    m_window.ExtendsContentIntoTitleBar(true);

    if (auto native = m_window.try_as<IWindowNative>()) {
        native->get_WindowHandle(&m_hwnd);
    }

    if (m_hwnd) {
        HICON hBig = static_cast<HICON>(LoadImageW(
            m_hInstance,
            MAKEINTRESOURCEW(IDI_APPICON),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTCOLOR | LR_SHARED));
        HICON hSmall = static_cast<HICON>(LoadImageW(
            m_hInstance,
            MAKEINTRESOURCEW(IDI_APPICON),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR | LR_SHARED));
        if (hBig) {
            SendMessageW(m_hwnd, WM_SETICON, ICON_BIG, reinterpret_cast<LPARAM>(hBig));
        }
        if (hSmall) {
            SendMessageW(m_hwnd, WM_SETICON, ICON_SMALL, reinterpret_cast<LPARAM>(hSmall));
        }

        if (auto appWindow = m_window.AppWindow()) {
            if (hBig || hSmall) {
                try {
                    appWindow.SetIcon(winrt::Microsoft::UI::GetIconIdFromIcon(hBig ? hBig : hSmall));
                } catch (...) {
                }
            }
            const UINT dpi = GetDpiForWindow(m_hwnd);
            const int scale = static_cast<int>(dpi ? dpi : 96);
            appWindow.Resize({MulDiv(kDefaultWidthDip, scale, 96), MulDiv(kDefaultHeightDip, scale, 96)});
        }

        m_updateNowMsg = sj_settings_update_now_msg();
        m_subclassed = SetWindowSubclass(
            m_hwnd,
            &MainWindow::SubclassProc,
            kMinSizeSubclassId,
            reinterpret_cast<DWORD_PTR>(this)) != FALSE;
    }

    m_rootGrid = muxc::Grid();
    m_rootGrid.Language(L"zh-TW");
    {
        muxc::RowDefinition titleRow;
        titleRow.Height(mux::GridLength{1.0, mux::GridUnitType::Auto});
        muxc::RowDefinition bodyRow;
        bodyRow.Height(mux::GridLength{1.0, mux::GridUnitType::Star});
        m_rootGrid.RowDefinitions().Append(titleRow);
        m_rootGrid.RowDefinitions().Append(bodyRow);
    }

    // Extended titlebar with 16x16 official icon + window title
    muxc::Grid titleBar;
    titleBar.Height(40.0);
    titleBar.Padding({16.0, 0.0, 16.0, 0.0});
    {
        muxc::ColumnDefinition iconCol;
        iconCol.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
        muxc::ColumnDefinition textCol;
        textCol.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
        titleBar.ColumnDefinitions().Append(iconCol);
        titleBar.ColumnDefinitions().Append(textCol);

        muxc::Image iconImg;
        iconImg.Width(16.0);
        iconImg.Height(16.0);
        iconImg.Margin({0.0, 0.0, 10.0, 0.0});
        iconImg.VerticalAlignment(mux::VerticalAlignment::Center);
        if (auto src = CreateIconBitmap(m_hInstance, 32)) {
            iconImg.Source(src);
        }
        muxc::Grid::SetColumn(iconImg, 0);

        muxc::TextBlock titleTb;
        titleTb.Text(title);
        titleTb.FontFamily(FontText());
        titleTb.FontSize(12.0);
        titleTb.VerticalAlignment(mux::VerticalAlignment::Center);
        muxc::Grid::SetColumn(titleTb, 1);

        titleBar.Children().Append(iconImg);
        titleBar.Children().Append(titleTb);
    }
    muxc::Grid::SetRow(titleBar, 0);
    m_rootGrid.Children().Append(titleBar);

    // NavigationView (220px left pane, 6 items)
    m_navView = muxc::NavigationView();
    muxa::AutomationProperties::SetAutomationId(m_navView, L"100");
    m_navView.Language(L"zh-TW");
    m_navView.OpenPaneLength(220.0);
    m_navView.IsSettingsVisible(false);
    m_navView.IsBackButtonVisible(muxc::NavigationViewBackButtonVisible::Collapsed); // SelectPage shows it on kUserWordsPage and kInspectPage
    m_navView.IsBackEnabled(true);
    m_navView.IsPaneToggleButtonVisible(false);
    m_navView.PaneDisplayMode(muxc::NavigationViewPaneDisplayMode::Left);
    m_navView.IsPaneOpen(true);
    m_navView.CompactModeThresholdWidth(0.0);
    m_navView.ExpandedModeThresholdWidth(0.0);

    struct NavSpec {
        wchar_t const* id;
        wchar_t const* label;
        wchar_t const* glyph;
    };
    constexpr std::array<NavSpec, 6> kNavSpecs{{
        {L"nav_0", L"一般", L"\uE713"},
        {L"nav_1", L"選字", L"\uE8C1"},
        {L"nav_2", L"外觀", L"\uE771"},
        {L"nav_3", L"選字記憶", L"\uE81C"},
        {L"nav_4", L"診斷", L"\uE9D9"},
        {L"nav_5", L"關於", L"\uE946"},
    }};

    for (size_t i = 0; i < kNavSpecs.size(); ++i) {
        muxc::NavigationViewItem item;
        muxa::AutomationProperties::SetAutomationId(item, kNavSpecs[i].id);
        muxa::AutomationProperties::SetName(item, kNavSpecs[i].label);
        item.Content(winrt::box_value(kNavSpecs[i].label));
        item.Tag(winrt::box_value(static_cast<int32_t>(i)));
        item.FontFamily(FontText());
        muxc::FontIcon icon;
        icon.Glyph(kNavSpecs[i].glyph);
        item.Icon(icon);
        m_navView.MenuItems().Append(item);
        m_navItems[i] = item;
    }

    m_pageScroller = muxc::ScrollViewer();
    m_pageScroller.VerticalScrollBarVisibility(muxc::ScrollBarVisibility::Auto);
    m_pageScroller.HorizontalScrollBarVisibility(muxc::ScrollBarVisibility::Disabled);
    m_navView.Content(m_pageScroller);

    muxc::Grid::SetRow(m_navView, 1);
    m_rootGrid.Children().Append(m_navView);
    m_window.Content(m_rootGrid);
    m_window.SetTitleBar(titleBar);

    std::weak_ptr<MainWindow> weak = weak_from_this();

    m_pageScroller.SizeChanged([weak](auto&&, auto&&) {
        if (auto self = weak.lock()) {
            self->FitPageWidth();
        }
    });

    m_navView.SelectionChanged([weak](
        muxc::NavigationView const&,
        muxc::NavigationViewSelectionChangedEventArgs const& args) {
        auto self = weak.lock();
        if (!self || self->m_syncing) {
            return;
        }
        if (auto item = args.SelectedItem().try_as<muxc::NavigationViewItem>()) {
            if (auto tag = item.Tag()) {
                const int32_t page = winrt::unbox_value<int32_t>(tag);
                if (self->m_activePage != kUserWordsPage || self->LeaveUserWords(page)) {
                    self->SelectPage(page);
                    return;
                }
                // Not left yet, so the menu goes back to where the window is. Not from here: the selection is still being changed.
                self->m_dispatcher.TryEnqueue([weak]() {
                    if (auto s = weak.lock(); s && s->m_activePage == kUserWordsPage) {
                        SyncGuard guard(s->m_syncing);
                        s->m_navView.SelectedItem(s->m_navItems[kMemoryPage]);
                    }
                });
            }
        }
    });

    // Back from kUserWordsPage and kInspectPage: the back button, and 選字記憶 in the menu, which is selected already and so changes no selection.
    m_navView.BackRequested([weak](auto&&, auto&&) {
        auto self = weak.lock();
        if (self && (self->m_activePage == kInspectPage || (self->m_activePage == kUserWordsPage && self->LeaveUserWords(kMemoryPage)))) {
            self->SelectPage(kMemoryPage);
        }
    });
    m_navView.ItemInvoked([weak](auto&&, muxc::NavigationViewItemInvokedEventArgs const& args) {
        auto self = weak.lock();
        if (!self || (self->m_activePage != kUserWordsPage && self->m_activePage != kInspectPage)) {
            return;
        }
        auto item = args.InvokedItemContainer();
        if (item && item == self->m_navItems[kMemoryPage] && (self->m_activePage == kInspectPage || self->LeaveUserWords(kMemoryPage))) {
            self->SelectPage(kMemoryPage);
        }
    });

    m_window.Activated([weak](auto&&, mux::WindowActivatedEventArgs const& args) {
        auto self = weak.lock();
        if (!self) {
            return;
        }
        if (args.WindowActivationState() != mux::WindowActivationState::Deactivated) {
            self->m_windowActive = true;
            self->RefreshExternal();
            self->RefreshUserWords();
            self->UpdateReadingKeys(); // the layout may have been changed in the menu of the input method
        } else {
            self->m_windowActive = false;
            self->HoldReadingKeys();
        }
    });

    m_window.Closed([weak](auto&&, mux::WindowEventArgs const& args) {
        auto self = weak.lock();
        if (!self) {
            return;
        }
        if (self->m_activePage == kUserWordsPage && !self->LeaveUserWords(kCloseWindow)) {
            // A removal or a clearing is not over. The window closes by itself when it has worked, and stays to say so when it has not.
            args.Handled(true);
            return;
        }
        self->m_pendingInAppUpdate = false;
        // S8-SEC-13: cancel any active in-app download + short join so partial staged files are mark_deleted immediately.
        if (self->m_updatePollTimer) {
            self->m_updatePollTimer.Stop();
            self->m_updatePollTimer = nullptr;
        }
        if (self->m_updatingInApp) {
            sj_settings_cancel_in_app_update();
            self->m_updatingInApp = false;
        }
        if (self->m_hwnd && self->m_subclassed) {
            RemoveWindowSubclass(self->m_hwnd, &MainWindow::SubclassProc, kMinSizeSubclassId);
            self->m_subclassed = false;
        }
        if (self->m_readingFillTimer) {
            self->m_readingFillTimer.Stop();
            self->m_readingFillTimer = nullptr;
        }
        self->m_windowActive = false;
        self->m_pauseReassertWaiting = false;
        self->m_userWords.reset();
        self->m_inspect.reset();
        self->m_readingFill.reset();
        self->m_imePause.reset();
        self->m_hwnd = nullptr;
    });

    m_rootGrid.ActualThemeChanged([weak](auto&&, auto&&) {
        if (auto self = weak.lock()) {
            self->ApplyThemeBrushes();
        }
    });

    // Every press in the window, also those that a button has taken: sj_user_words_pointer_down.
    m_rootGrid.AddHandler(
        mux::UIElement::PointerPressedEvent(),
        winrt::box_value(mux::Input::PointerEventHandler([weak](auto&&, mux::Input::PointerRoutedEventArgs const& args) {
            if (auto self = weak.lock()) {
                auto point = args.GetCurrentPoint(self->m_rootGrid);
                const auto at = point.Position();
                sj_user_words_pointer_down(self->m_userWords.get(), point.Timestamp(), at.X, at.Y);
            }
        })),
        true);
    // And the end of each: sj_user_words_press_ended.
    m_rootGrid.AddHandler(
        mux::UIElement::PointerReleasedEvent(),
        winrt::box_value(mux::Input::PointerEventHandler([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                sj_user_words_press_ended(self->m_userWords.get());
            }
        })),
        true);
    m_rootGrid.AddHandler(
        mux::UIElement::KeyUpEvent(),
        winrt::box_value(mux::Input::KeyEventHandler([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                sj_user_words_press_ended(self->m_userWords.get());
            }
        })),
        true);

    if (sj_settings_initial_action() == SJ_SETTINGS_ACTION_UPDATE_NOW) {
        HandleUpdateNowTrigger();
    } else {
        {
            SyncGuard guard(m_syncing);
            m_navView.SelectedItem(m_navItems[0]);
        }
        SelectPage(0);
    }
}

void MainWindow::Show() {
    m_window.Activate();
}

void MainWindow::ApplyThemeBrushes() {
    auto cardBg = ThemeBrush(L"CardBackgroundFillColorDefaultBrush");
    auto cardStroke = ThemeBrush(L"CardStrokeColorDefaultBrush");
    auto secFg = ThemeBrush(L"TextFillColorSecondaryBrush");
    if (cardBg && cardStroke) {
        for (auto const& card : m_cardPanels) {
            card.Background(cardBg);
            card.BorderBrush(cardStroke);
        }
    }
    if (cardStroke) {
        for (auto const& div : m_themedDividers) {
            div.Background(cardStroke);
        }
        if (m_ctrls.appList) {
            m_ctrls.appList.BorderBrush(cardStroke);
        }
    }
    if (secFg) {
        for (auto const& tb : m_themedSubtitles) {
            tb.Foreground(secFg);
        }
    }
    if (m_ctrls.uwMessage) {
        if (auto br = ThemeBrush(m_ctrls.uwMessageIsError ? L"SystemFillColorCriticalBrush" : L"TextFillColorSecondaryBrush")) {
            m_ctrls.uwMessage.Foreground(br);
        }
    }
    UpdateDynamicControls();
}

void MainWindow::SelectPage(int pageIndex) {
    if (pageIndex < 0 || pageIndex > kInspectPage) {
        return;
    }
    m_pendingInAppUpdate = false;
    const bool pageChanged = (m_activePage != pageIndex);
    if (pageChanged && m_activePage == kInspectPage) {
        sj_inspect_clear(m_inspect.get());
    }
    if (pageChanged && m_activePage == kUserWordsPage) {
        sj_reading_fill_clear(m_readingFill.get());
        if (m_readingFillTimer) {
            m_readingFillTimer.Stop();
        }
    }
    if (pageChanged) {
        sj_ime_pause_release(m_imePause.get());
    }
    m_activePage = pageIndex;
    if (pageChanged) {
        m_navView.IsBackButtonVisible(
            (pageIndex == kUserWordsPage || pageIndex == kInspectPage) ? muxc::NavigationViewBackButtonVisible::Visible : muxc::NavigationViewBackButtonVisible::Collapsed);
        BuildActivePage();
    }
    if (pageIndex == 1 || pageIndex == 3 || pageIndex == 4 || pageIndex == 5) {
        RefreshExternal();
    } else {
        UpdateDynamicControls();
    }
    if (pageIndex == kMemoryPage) {
        RefreshUserWords();
    } else if (pageIndex == kUserWordsPage) {
        sj_user_words_open(m_userWords.get());
        UpdateUserWords();
    }
}

void MainWindow::BuildActivePage() {
    m_cardPanels.clear();
    m_themedDividers.clear();
    m_themedSubtitles.clear();
    m_ctrls.Reset();

    mux::UIElement page{nullptr};
    switch (m_activePage) {
    case 0: page = BuildPage0General(); break;
    case 1: page = BuildPage1Candidates(); break;
    case 2: page = BuildPage2Appearance(); break;
    case 3: page = BuildPage3Memory(); break;
    case 4: page = BuildPage4Diagnostics(); break;
    case 5: page = BuildPage5About(); break;
    case kUserWordsPage: page = BuildPage6UserWords(); break;
    case kInspectPage: page = BuildPage7Inspect(); break;
    default: break;
    }
    m_pageScroller.Content(page);
    m_pageScroller.ChangeView(nullptr, 0.0, nullptr, true);
    FitPageWidth();
}

// Every page root is a StackPanel with MaxWidth 820 and Stretch alignment. When the viewport is wider than 820, WinUI centers the
// root by its desired width (the widest child, often well under 820) but draws it 820 wide, so the page sits too far right and its
// right side is cut off (issue #313). An explicit width, the viewport capped at the page's MaxWidth, makes the desired and the drawn
// width the same, so the page is centered and fits.
void MainWindow::FitPageWidth() {
    if (!m_pageScroller) {
        return;
    }
    auto fe = m_pageScroller.Content().try_as<mux::FrameworkElement>();
    const double viewport = m_pageScroller.ViewportWidth();
    if (!fe || !(viewport > 0.0)) {
        return;
    }
    fe.Width(std::min(viewport, fe.MaxWidth()));
}

void MainWindow::RefreshExternal() {
    RefreshExternalInto(m_state, !m_checkingUpdate);
    UpdateDynamicControls();
}

void MainWindow::UpdateDynamicControls() {
    auto const& s = m_state.settings;
    auto const& h = m_state.host;
    auto const& u = m_state.update;

    auto setToggleEnabled = [](ToggleBinding const& tb, bool enabled) {
        if (tb.toggle) {
            tb.toggle.IsEnabled(enabled);
        }
        if (tb.stateLabel) {
            if (auto br = ThemeBrush(enabled ? L"TextFillColorPrimaryBrush" : L"TextFillColorDisabledBrush")) {
                tb.stateLabel.Foreground(br);
            }
        }
    };

    // Page 0
    const bool msScheme = (s.key_scheme == 1);
    const bool pinyinLayout = (s.layout == 2 || s.layout == 3);
    // Key scheme 1 reads the mark layout for its Shift symbols only, and only when they are full-width (docs/spec/keys-and-composition.md 4.1.5).
    const bool msPunct = msScheme && (pinyinLayout || s.shift_punct == 0);
    if (m_ctrls.punctLayoutCombo) {
        const int wantMode = msPunct ? 1 : (pinyinLayout ? 2 : 0);
        if (m_ctrls.punctLayoutComboMode != wantMode) {
            SyncGuard guard(m_syncing);
            m_ctrls.punctLayoutCombo.Items().Clear();
            if (wantMode == 1) {
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"微軟注音（原廠）"));
                m_ctrls.punctLayoutCombo.SelectedIndex(0);
            } else if (wantMode == 2) {
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"蘋果"));
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"小麥"));
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"拼音／雙拼"));
                m_ctrls.punctLayoutCombo.SelectedIndex(s.punct_layout == 3 ? 2 : (s.punct_layout == 1 ? 1 : 0));
            } else {
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"蘋果"));
                m_ctrls.punctLayoutCombo.Items().Append(winrt::box_value(L"小麥"));
                m_ctrls.punctLayoutCombo.SelectedIndex(s.punct_layout == 1 ? 1 : 0);
            }
            m_ctrls.punctLayoutComboMode = wantMode;
        }
        m_ctrls.punctLayoutCombo.IsEnabled(!msPunct);
    }
    if (m_ctrls.punctSubtitle) {
        if (msScheme && !msPunct) {
            m_ctrls.punctSubtitle.Text(L"只影響 Shift＋符號（目前設為全形）；其他標點鍵照微軟注音");
        } else if (msScheme) {
            m_ctrls.punctSubtitle.Text(
                pinyinLayout ? L"微軟注音模式一律採用原廠標點；按鍵習慣切回 Mac 可選擇蘋果、小麥或拼音／雙拼"
                             : L"微軟注音模式一律採用原廠標點；按鍵習慣切回 Mac，或把「Shift＋符號」設為全形，就可選擇蘋果或小麥");
        } else if (!pinyinLayout && s.punct_layout == 3) {
            m_ctrls.punctSubtitle.Text(
                L"已保留拼音／雙拼標點設定，切回雙拼或漢語拼音時自動恢復");
        } else {
            m_ctrls.punctSubtitle.Text(L"選擇全形標點符號的按鍵組合");
        }
    }
    // The key-habit details: the combo shows the stored choice, the subtitle says what following the key habit is now.
    auto setDetail = [this](muxc::ComboBox const& combo, muxc::TextBlock const& subtitle, uint8_t choice, bool enabled, std::wstring_view text) {
        if (combo) {
            if (combo.SelectedIndex() != static_cast<int>(choice)) {
                SyncGuard guard(m_syncing);
                combo.SelectedIndex(choice);
            }
            combo.IsEnabled(enabled);
        }
        if (subtitle) {
            subtitle.Text(text);
        }
    };
    setDetail(
        m_ctrls.shiftPunctCombo,
        m_ctrls.shiftPunctSubtitle,
        s.shift_punct,
        msScheme && !pinyinLayout,
        pinyinLayout ? L"雙拼與漢語拼音不使用此設定（已保留設定值）。"
            : msScheme ? L"跟隨按鍵習慣時：半形。選「全形」時，例如 Shift+, 是「，」、Shift+/ 是「？」；標點排列裡沒有的鍵仍是半形。"
                       : L"Mac 按鍵習慣本來就打全形；要半形請用下方「部分符號使用半形」。");
    setDetail(
        m_ctrls.ctrlPunctCombo,
        m_ctrls.ctrlPunctSubtitle,
        s.ctrl_punct_mode,
        true,
        msScheme
            ? L"跟隨按鍵習慣時：開啟。Ctrl 加 , . ; ' [ ] 打出「，。；、【】」，Ctrl+Shift 加 1 / ; [ ] 打出「！？：｛｝」。關閉後，這些組合鍵交給 App。"
            : L"跟隨按鍵習慣時：關閉。Ctrl 加 , . ; ' [ ] 打出「，。；、【】」，Ctrl+Shift 加 1 / ; [ ] 打出「！？：｛｝」。開啟後，中文狀態下這些組合鍵不再交給 App。");
    setDetail(
        m_ctrls.backtickCombo,
        m_ctrls.backtickSubtitle,
        s.backtick_key,
        !pinyinLayout,
        pinyinLayout ? L"雙拼與漢語拼音維持原有的 ` 標點前導鍵，不使用此設定（已保留設定值）。"
            : msScheme ? L"跟隨按鍵習慣時：下一個鍵打全形，例如 ` 1 是「１」、` ' 是「、」。特殊符號表用方向鍵、數字鍵或滑鼠選取，按 Esc 或 Backspace 關閉。間隔號「·」在「部分符號使用半形」勾了 ` 時是半形 `。"
                       : L"跟隨按鍵習慣時：輸入間隔號「·」（「部分符號使用半形」勾了 ` 時是半形 `）。「下一個鍵打全形」例如 ` 1 是「１」、` ' 是「、」。特殊符號表用方向鍵、數字鍵或滑鼠選取，按 Esc 或 Backspace 關閉。");
    setDetail(
        m_ctrls.shiftLetterCombo,
        m_ctrls.shiftLetterSubtitle,
        s.shift_letter,
        !pinyinLayout,
        pinyinLayout ? L"雙拼與漢語拼音不使用此設定（已保留設定值）。"
            : s.layout == 1 ? (msScheme ? L"跟隨按鍵習慣時：插入大寫字母。倚天排列不能在組字中開始打英文，選了等於跟隨。"
                                        : L"跟隨按鍵習慣時：送出組字區的字，字母交給 App。倚天排列不能在組字中開始打英文，選了等於跟隨。")
            : msScheme ? L"跟隨按鍵習慣時：插入大寫字母。中英混打關著或可省略韻母開著時不能打英文，選「開始打英文」等於跟隨。組字區空白時不受這個設定影響。"
                       : L"跟隨按鍵習慣時：開始打英文。中英混打關著或可省略韻母開著時不能打英文，改成送出組字區的字，字母交給 App。組字區空白時不受這個設定影響。");
    const bool spaceBehEnabled = (s.layout == 0 || s.layout == 1);
    if (m_ctrls.spaceBehaviorCombo) {
        m_ctrls.spaceBehaviorCombo.IsEnabled(spaceBehEnabled);
    }
    if (m_ctrls.spaceBehaviorSubtitle) {
        if (spaceBehEnabled) {
            m_ctrls.spaceBehaviorSubtitle.Text(
                L"「句尾送出並加空格」在句尾把整句送出再加空格，句中則插入空格；「插入空格」留在組字區可再編輯（兩者皆改用 ↓ 選字，注音一聲與候選窗照舊）。");
        } else {
            m_ctrls.spaceBehaviorSubtitle.Text(
                L"雙拼與漢語拼音以空白鍵選字，不適用此設定（已保留設定值）。");
        }
    }
    if (m_ctrls.shiftEnterCommitOnlySubtitle) {
        if (s.layout == 3) {
            m_ctrls.shiftEnterCommitOnlySubtitle.Text(
                L"關閉時，按下會保留組字。開啟後，會把已選字和還沒轉換的拼音字母輸入到 App。組字區空白時，按鍵照常交給 App。");
        } else {
            m_ctrls.shiftEnterCommitOnlySubtitle.Text(
                L"關閉時，確認組字後，App 仍可能換行。開啟後，善解會攔下這次按鍵，讓你留在同一行繼續輸入。組字區空白時，按鍵照常交給 App。");
        }
    }
    setDetail(
        m_ctrls.userWordMarkingCombo,
        m_ctrls.userWordMarkingSubtitle,
        s.user_word_marking,
        !pinyinLayout,
        pinyinLayout ? L"雙拼與漢語拼音不使用此設定（已保留設定值）。"
                     : L"組字時按住 Shift 用 ← → 圈選 2 到 8 個字，再按 Enter 加進自訂詞。適用標準與倚天排列。");
    if (m_ctrls.halfPunctResetBtn) {
        m_ctrls.halfPunctResetBtn.IsEnabled(s.half_punct);
    }
    for (auto const& [bit, cb] : m_ctrls.halfPunctChecks) {
        const bool layoutBlocked =
            (s.layout == 1 && (bit == 22 || bit == 26))
            || ((s.layout == 2 || s.layout == 3) && bit == 22);
        cb.IsEnabled(s.half_punct && !layoutBlocked);
    }
    if (m_ctrls.etenNote) {
        if (s.layout == 1) {
            m_ctrls.etenNote.Text(L"倚天排列下 '、= 為注音鍵，維持注音。");
            m_ctrls.etenNote.Visibility(mux::Visibility::Visible);
        } else if (s.layout == 2) {
            m_ctrls.etenNote.Text(L"雙拼下 = 用於候選翻頁（組字區空時直接送出半形）。");
            m_ctrls.etenNote.Visibility(mux::Visibility::Visible);
        } else if (s.layout == 3) {
            m_ctrls.etenNote.Text(L"漢語拼音下 = 用於候選翻頁（組字區空時直接送出半形）。");
            m_ctrls.etenNote.Visibility(mux::Visibility::Visible);
        } else {
            m_ctrls.etenNote.Visibility(mux::Visibility::Collapsed);
        }
    }
    if (m_ctrls.shuangpinCard) {
        m_ctrls.shuangpinCard.Visibility(s.layout == 2 ? mux::Visibility::Visible : mux::Visibility::Collapsed);
    }
    if (m_ctrls.shuangpinResetBtn) {
        m_ctrls.shuangpinResetBtn.IsEnabled(s.shuangpin_scheme != 0 || s.shuangpin_custom_installed || m_shuangpinResetIncomplete);
    }
    if (m_ctrls.appToggleBtn) {
        m_ctrls.appToggleBtn.IsEnabled(!s.app_profiles.empty());
    }
    if (m_ctrls.appRemoveBtn) {
        m_ctrls.appRemoveBtn.IsEnabled(!s.app_profiles.empty());
    }

    // Page 1
    const bool zhuyinLayout = (s.layout == 0 || s.layout == 1);
    const bool candFwdEnabled = !msScheme && zhuyinLayout;
    if (m_ctrls.candidateForwardToggle.toggle) {
        // Under Microsoft Zhuyin + Zhuyin layout, Down arrow always selects forward from cursor right;
        // display the disabled switch as On without mutating the stored preference.
        const bool visualOn = (msScheme && zhuyinLayout) ? true : s.candidate_forward;
        SyncGuard guard(m_syncing);
        if (m_ctrls.candidateForwardToggle.toggle.IsOn() != visualOn) {
            m_ctrls.candidateForwardToggle.toggle.IsOn(visualOn);
        }
        if (m_ctrls.candidateForwardToggle.stateLabel) {
            m_ctrls.candidateForwardToggle.stateLabel.Text(visualOn ? L"開啟" : L"關閉");
        }
    }
    setToggleEnabled(m_ctrls.candidateForwardToggle, candFwdEnabled);
    if (m_ctrls.candidateForwardSubtitle) {
        if (!zhuyinLayout) {
            m_ctrls.candidateForwardSubtitle.Text(
                L"雙拼與漢語拼音不使用此設定；鍵盤排列切回注音（標準／倚天）且按鍵習慣為 Mac 時生效。");
        } else if (msScheme) {
            m_ctrls.candidateForwardSubtitle.Text(
                L"微軟注音按鍵習慣的 ↓ 已固定從游標右側選字；按鍵習慣切回 Mac 可調整此項。");
        } else {
            m_ctrls.candidateForwardSubtitle.Text(
                L"按空白鍵或 ↓ 選字時，從游標右邊的字開始列候選；游標在句尾時選最後一個字。例如「你｜好」會選「好」。");
        }
    }
    if (m_ctrls.selectionKeysCombo) {
        m_ctrls.selectionKeysCombo.IsEnabled(zhuyinLayout);
    }
    if (m_ctrls.selectionKeysSubtitle) {
        if (zhuyinLayout) {
            m_ctrls.selectionKeysSubtitle.Text(
                L"候選窗開著，或按 Tab 進入預測列後，也可以用 A S D F G H J K L 選第 1 到 9 個。數字鍵照樣能選。候選窗開著時，這九個鍵不能直接接著打注音，要先選完或按 Esc。");
        } else {
            m_ctrls.selectionKeysSubtitle.Text(
                L"雙拼與漢語拼音不使用此設定（已保留設定值）。");
        }
    }
    setToggleEnabled(m_ctrls.browserFirstToggle, s.prediction && s.layout != 2 && s.layout != 3);
    setToggleEnabled(m_ctrls.abbrevToggle, s.prediction && s.layout != 2 && s.layout != 3);

    const bool stdLayout = (s.layout == 0);
    setToggleEnabled(m_ctrls.englishToggle, stdLayout || s.layout == 2);
    setToggleEnabled(m_ctrls.engRawPreeditToggle, stdLayout && s.english && !s.abbreviation);
    if (m_ctrls.engRawPreeditSubtitle) {
        if (msScheme) {
            m_ctrls.engRawPreeditSubtitle.Text(
                L"先顯示英文字母，聲調鍵與空白鍵仍照原規則判斷中英文；不改變選字；Backspace 一次刪一個畫面上的按鍵。離開輸入欄位時送出畫面上的文字（微軟注音按鍵習慣下按 Enter 不送出未完成音節；切回 Mac 時按 Enter 亦可送出）。");
        } else {
            m_ctrls.engRawPreeditSubtitle.Text(
                L"先顯示英文字母，聲調鍵與空白鍵仍照原規則判斷中英文；不改變選字；Backspace 一次刪一個畫面上的按鍵。Enter 或離開輸入欄位時送出畫面上的文字。");
        }
    }
    // docs/spec/english-mixed.md §4.8: wherever Shift+letter opens an English run.
    setToggleEnabled(m_ctrls.engLowerFirstToggle, s.english && ((stdLayout && !s.abbreviation) || s.layout == 2));
    if (m_ctrls.engLowerFirstSubtitle) {
        if (stdLayout && (s.shift_letter == 1 || (msScheme && s.shift_letter == 0))) {
            m_ctrls.engLowerFirstSubtitle.Text(
                L"按 Shift＋字母開始打英文時，第一個字母顯示並送出小寫（例如 bug）。同一段英文裡還有別的大寫就不變（例如 API）；GitHub、macOS 這類寫法和 K書、T恤 也不受影響。組字區有字時按 Shift＋字母，目前是插入一個大寫字母，不受這個設定影響；「一般」頁的「組字中按 Shift＋字母」可以改成開始打英文。");
        } else {
            m_ctrls.engLowerFirstSubtitle.Text(
                L"按 Shift＋字母開始打英文時，第一個字母顯示並送出小寫（例如 bug）。同一段英文裡還有別的大寫就不變（例如 API）；GitHub、macOS 這類寫法和 K書、T恤 也不受影響。");
        }
    }
    setToggleEnabled(m_ctrls.engKeyOrderToggle, stdLayout && s.english);
    setToggleEnabled(m_ctrls.engRevGuardToggle, stdLayout && s.english && s.english_key_order);
    setToggleEnabled(m_ctrls.engOverwriteToggle, stdLayout && s.english);
    if (m_ctrls.shiftSide) {
        m_ctrls.shiftSide.IsEnabled(s.shift_toggle);
    }
    if (m_ctrls.shiftConflictNote) {
        m_ctrls.shiftConflictNote.Visibility(
            s.shift_toggle ? mux::Visibility::Visible : mux::Visibility::Collapsed);
    }

    setToggleEnabled(m_ctrls.rerankToggle, s.demote_sensitive);
    if (m_ctrls.rerankLevelCombo) {
        m_ctrls.rerankLevelCombo.IsEnabled(
            s.demote_sensitive && s.rerank && h.rerank_level_enabled_by_host);
    }
    const bool fuzzySoundEnabled = (s.layout != 3);
    for (auto const& cb : m_ctrls.fuzzySoundChecks) {
        if (cb) {
            cb.IsEnabled(fuzzySoundEnabled);
        }
    }
    if (m_ctrls.fuzzyAdjacentCheck) {
        m_ctrls.fuzzyAdjacentCheck.IsEnabled(stdLayout);
    }
    if (m_ctrls.fuzzyOneSymCheck) {
        m_ctrls.fuzzyOneSymCheck.IsEnabled(s.layout != 2 && s.layout != 3);
    }

    // Page 3
    if (m_ctrls.memoryStatus) {
        m_ctrls.memoryStatus.Text(json::Utf8ToHstring(h.memory_status_text));
    }

    // Page 4
    if (m_ctrls.diagCopyBtn) {
        m_ctrls.diagCopyBtn.IsEnabled(s.diag_log && !h.diag_empty);
    }

    // Page 5
    setToggleEnabled(m_ctrls.notifyToggle, u.auto_check);
    if (m_ctrls.intervalCombo) {
        const int wantIdx = UpdateIntervalIndex(u.check_interval_secs);
        if (m_ctrls.intervalCombo.SelectedIndex() != wantIdx) {
            SyncGuard guard(m_syncing);
            m_ctrls.intervalCombo.SelectedIndex(wantIdx);
        }
        m_ctrls.intervalCombo.IsEnabled(u.auto_check);
    }
    if (m_ctrls.checkNowBtn) {
        m_ctrls.checkNowBtn.IsEnabled(!m_checkingUpdate && !m_updatingInApp);
    }
    if (m_ctrls.updateStatus) {
        m_ctrls.updateStatus.Text(FormatUpdateStatusText(u, m_checkingUpdate));
    }
    const bool hasAvail = (u.status == "available" && u.has_available_version);
    const bool showUpdateBtn = !m_checkingUpdate && !m_updatingInApp && hasAvail;
    if (m_ctrls.downloadBtn) {
        m_ctrls.downloadBtn.Visibility(showUpdateBtn ? mux::Visibility::Visible : mux::Visibility::Collapsed);
        m_ctrls.downloadBtn.IsEnabled(showUpdateBtn);
        if (showUpdateBtn) {
            m_ctrls.downloadBtn.Content(winrt::box_value(winrt::hstring(
                L"立即更新 " +
                std::to_wstring(u.avail_major) + L"." +
                std::to_wstring(u.avail_minor) + L"." +
                std::to_wstring(u.avail_patch))));
        }
    }
    if (m_ctrls.updateCancelBtn) {
        m_ctrls.updateCancelBtn.Visibility(m_updatingInApp ? mux::Visibility::Visible : mux::Visibility::Collapsed);
        m_ctrls.updateCancelBtn.IsEnabled(m_updatingInApp);
    }
    if (m_ctrls.updateProgress) {
        if (m_updatingInApp) {
            m_ctrls.updateProgress.Visibility(mux::Visibility::Visible);
            if (m_inAppUpdate.phase == "downloading" && m_inAppUpdate.bytes_total > 0) {
                m_ctrls.updateProgress.IsIndeterminate(false);
                const double pct = std::clamp(
                    (static_cast<double>(m_inAppUpdate.bytes_done) * 100.0) / static_cast<double>(m_inAppUpdate.bytes_total),
                    0.0,
                    100.0);
                m_ctrls.updateProgress.Value(pct);
            } else {
                m_ctrls.updateProgress.IsIndeterminate(true);
            }
        } else {
            m_ctrls.updateProgress.Visibility(mux::Visibility::Collapsed);
        }
    }
    if (m_ctrls.updateInAppNote) {
        winrt::hstring note;
        if (m_updatingInApp) {
            if (m_inAppUpdate.phase == "checking") {
                note = L"正在驗證更新資訊…";
            } else if (m_inAppUpdate.phase == "downloading") {
                if (m_inAppUpdate.bytes_total > 0) {
                    const uint64_t doneMb = m_inAppUpdate.bytes_done / (1024u * 1024u);
                    const uint64_t totalMb = std::max<uint64_t>(1u, m_inAppUpdate.bytes_total / (1024u * 1024u));
                    const uint64_t pct = std::min<uint64_t>(100u, (m_inAppUpdate.bytes_done * 100u) / m_inAppUpdate.bytes_total);
                    note = winrt::hstring(
                        L"正在下載安裝程式… " + std::to_wstring(pct) + L"%（" +
                        std::to_wstring(doneMb) + L" / " + std::to_wstring(totalMb) + L" MB）");
                } else {
                    note = L"正在下載安裝程式…";
                }
            } else if (m_inAppUpdate.phase == "verifying") {
                note = L"正在驗證檔案完整性與數位簽章…";
            } else if (m_inAppUpdate.phase == "launching") {
                note = L"正在啟動安裝程式…";
            }
        } else if (m_inAppUpdate.phase == "error" && !m_inAppUpdate.error_text.empty()) {
            note = json::Utf8ToHstring(m_inAppUpdate.error_text);
        } else if (m_inAppUpdate.phase == "cancelled") {
            note = L"已取消更新。";
        }
        m_ctrls.updateInAppNote.Text(note);
        m_ctrls.updateInAppNote.Visibility(note.empty() ? mux::Visibility::Collapsed : mux::Visibility::Visible);
    }
    if (m_ctrls.updateFallbackLink) {
        const bool showFallback = hasAvail || m_inAppUpdate.phase == "error" || m_inAppUpdate.phase == "cancelled";
        m_ctrls.updateFallbackLink.Visibility(showFallback ? mux::Visibility::Visible : mux::Visibility::Collapsed);
    }
}

muxc::TextBlock MainWindow::MakePageTitle(std::wstring_view text) {
    muxc::TextBlock tb;
    tb.Text(text);
    tb.FontFamily(FontDisplay());
    tb.FontSize(28.0);
    tb.FontWeight(mut::FontWeights::SemiBold());
    tb.Margin({0.0, 0.0, 0.0, 12.0});
    return tb;
}

muxc::TextBlock MainWindow::MakeSectionHeader(std::wstring_view text) {
    muxc::TextBlock tb;
    tb.Text(text);
    tb.FontFamily(FontText());
    tb.FontSize(14.0);
    tb.FontWeight(mut::FontWeights::SemiBold());
    tb.Margin({0.0, 12.0, 0.0, 4.0});
    return tb;
}

muxc::Border MainWindow::MakeCard(mux::UIElement const& content, mux::Thickness padding) {
    muxc::Border card;
    if (auto bg = ThemeBrush(L"CardBackgroundFillColorDefaultBrush")) {
        card.Background(bg);
    }
    if (auto stroke = ThemeBrush(L"CardStrokeColorDefaultBrush")) {
        card.BorderBrush(stroke);
    }
    card.BorderThickness({1.0, 1.0, 1.0, 1.0});
    card.CornerRadius({4.0, 4.0, 4.0, 4.0});
    card.Padding(padding);
    card.Child(content);
    m_cardPanels.push_back(card);
    return card;
}

muxc::Border MainWindow::MakeSettingCard(
    std::wstring_view title,
    std::wstring_view subtitle,
    mux::UIElement const& rightControl,
    muxc::TextBlock* outSubtitle) {
    muxc::Grid grid;
    muxc::ColumnDefinition leftCol;
    leftCol.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
    muxc::ColumnDefinition rightCol;
    rightCol.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
    grid.ColumnDefinitions().Append(leftCol);
    grid.ColumnDefinitions().Append(rightCol);

    muxc::StackPanel textStack;
    textStack.Spacing(2.0);
    textStack.Margin({0.0, 0.0, 16.0, 0.0});
    textStack.VerticalAlignment(mux::VerticalAlignment::Center);

    muxc::TextBlock titleTb;
    titleTb.Text(title);
    titleTb.FontFamily(FontText());
    titleTb.FontSize(14.0);
    titleTb.FontWeight(mut::FontWeights::Normal());
    titleTb.TextWrapping(mux::TextWrapping::Wrap);
    textStack.Children().Append(titleTb);

    if (!subtitle.empty() || outSubtitle != nullptr) {
        muxc::TextBlock subTb;
        subTb.Text(subtitle);
        subTb.FontFamily(FontText());
        subTb.FontSize(12.0);
        subTb.FontWeight(mut::FontWeights::Normal());
        subTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { subTb.Foreground(br); }
        m_themedSubtitles.push_back(subTb);
        textStack.Children().Append(subTb);
        if (outSubtitle) {
            *outSubtitle = subTb;
        }
    }

    muxc::Grid::SetColumn(textStack, 0);
    grid.Children().Append(textStack);

    if (rightControl) {
        if (auto fe = rightControl.try_as<mux::FrameworkElement>()) {
            fe.VerticalAlignment(mux::VerticalAlignment::Center);
            fe.HorizontalAlignment(mux::HorizontalAlignment::Right);
            muxc::Grid::SetColumn(fe, 1);
        }
        grid.Children().Append(rightControl);
    }

    return MakeCard(grid);
}

MainWindow::ToggleBinding MainWindow::MakeToggle(
    uint32_t automationId,
    std::wstring_view accessibleName,
    bool isOn,
    std::function<bool(bool)> onChanged) {
    ToggleBinding binding;
    binding.stateLabel = muxc::TextBlock();
    binding.stateLabel.Text(isOn ? L"開啟" : L"關閉");
    binding.stateLabel.FontFamily(FontText());
    binding.stateLabel.FontSize(14.0);
    binding.stateLabel.VerticalAlignment(mux::VerticalAlignment::Center);

    binding.toggle = muxc::ToggleSwitch();
    muxa::AutomationProperties::SetAutomationId(binding.toggle, winrt::to_hstring(automationId));
    muxa::AutomationProperties::SetName(binding.toggle, accessibleName);
    binding.toggle.OnContent(winrt::box_value(L""));
    binding.toggle.OffContent(winrt::box_value(L""));
    binding.toggle.MinWidth(0.0);
    binding.toggle.Padding({0.0, 0.0, 0.0, 0.0});
    binding.toggle.IsOn(isOn);

    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto stateLbl = binding.stateLabel;
    binding.toggle.Toggled([weak, stateLbl, cb = std::move(onChanged)](
                               winrt::Windows::Foundation::IInspectable const& sender,
                               mux::RoutedEventArgs const&) {
        auto ts = sender.as<muxc::ToggleSwitch>();
        const bool on = ts.IsOn();
        stateLbl.Text(on ? L"開啟" : L"關閉");
        auto self = weak.lock();
        if (!self || self->m_syncing) {
            return;
        }
        if (!cb(on)) {
            {
                SyncGuard guard(self->m_syncing);
                ts.IsOn(!on);
                stateLbl.Text(!on ? L"開啟" : L"關閉");
            }
            self->ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            return;
        }
        self->UpdateDynamicControls();
    });

    return binding;
}

MainWindow::ToggleBinding MainWindow::MakeCheckedBoolToggle(
    uint32_t automationId,
    std::wstring_view accessibleName,
    bool& field,
    char const* regValueName,
    std::function<void(bool)> onAfterWrite) {
    return MakeToggle(
        automationId,
        accessibleName,
        field,
        [&field, regValueName, after = std::move(onAfterWrite)](bool on) -> bool {
            if (!sj_settings_write_dword(regValueName, on ? 1u : 0u)) {
                return false;
            }
            field = on;
            if (after) {
                after(on);
            }
            return true;
        });
}

muxc::Border MainWindow::MakeBoolToggleCard(
    std::wstring_view title,
    std::wstring_view subtitle,
    uint32_t automationId,
    bool& field,
    char const* regValueName,
    ToggleBinding* outBinding,
    std::function<void(bool)> onAfterWrite) {
    auto binding = MakeCheckedBoolToggle(
        automationId,
        title,
        field,
        regValueName,
        std::move(onAfterWrite));

    muxc::StackPanel rightPanel;
    rightPanel.Orientation(muxc::Orientation::Horizontal);
    rightPanel.Spacing(12.0);
    rightPanel.Children().Append(binding.stateLabel);
    rightPanel.Children().Append(binding.toggle);

    if (outBinding) {
        *outBinding = binding;
    }
    return MakeSettingCard(title, subtitle, rightPanel);
}

muxc::ComboBox MainWindow::MakeCombo(
    uint32_t automationId,
    std::wstring_view accessibleName,
    std::vector<std::wstring_view> const& items,
    int selectedIndex,
    std::function<void(int)> onChanged) {
    muxc::ComboBox cb;
    muxa::AutomationProperties::SetAutomationId(cb, winrt::to_hstring(automationId));
    muxa::AutomationProperties::SetName(cb, accessibleName);
    cb.FontFamily(FontText());
    cb.MinWidth(160.0);
    for (auto item : items) {
        cb.Items().Append(winrt::box_value(item));
    }
    if (selectedIndex >= 0 && selectedIndex < static_cast<int>(items.size())) {
        cb.SelectedIndex(selectedIndex);
    }

    std::weak_ptr<MainWindow> weak = weak_from_this();
    cb.SelectionChanged([weak, handler = std::move(onChanged)](
                            winrt::Windows::Foundation::IInspectable const& sender,
                            muxc::SelectionChangedEventArgs const&) {
        auto self = weak.lock();
        if (!self || self->m_syncing) {
            return;
        }
        auto combo = sender.as<muxc::ComboBox>();
        const int idx = combo.SelectedIndex();
        if (idx >= 0) {
            handler(idx);
            self->UpdateDynamicControls();
        }
    });
    return cb;
}

muxc::ComboBox MainWindow::MakeCheckedCombo(
    uint32_t automationId,
    std::wstring_view accessibleName,
    std::vector<std::wstring_view> const& items,
    int selectedIndex,
    std::function<std::optional<int>(int)> onTryChange) {
    muxc::ComboBox cb;
    muxa::AutomationProperties::SetAutomationId(cb, winrt::to_hstring(automationId));
    muxa::AutomationProperties::SetName(cb, accessibleName);
    cb.FontFamily(FontText());
    cb.MinWidth(160.0);
    for (auto item : items) {
        cb.Items().Append(winrt::box_value(item));
    }
    if (selectedIndex >= 0 && selectedIndex < static_cast<int>(items.size())) {
        cb.SelectedIndex(selectedIndex);
    }

    std::weak_ptr<MainWindow> weak = weak_from_this();
    cb.SelectionChanged([weak, handler = std::move(onTryChange)](
                            winrt::Windows::Foundation::IInspectable const& sender,
                            muxc::SelectionChangedEventArgs const&) {
        auto self = weak.lock();
        if (!self || self->m_syncing) {
            return;
        }
        auto combo = sender.as<muxc::ComboBox>();
        const int idx = combo.SelectedIndex();
        if (idx < 0) {
            return;
        }
        if (auto rollbackIdx = handler(idx)) {
            {
                SyncGuard guard(self->m_syncing);
                combo.SelectedIndex(*rollbackIdx);
            }
            self->ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            return;
        }
        self->UpdateDynamicControls();
    });
    return cb;
}

muxc::CheckBox MainWindow::MakeBitCheckBox(
    uint32_t automationId,
    std::wstring_view label,
    uint32_t& maskField,
    uint8_t bitIndex,
    char const* regValueName,
    std::function<void()> onAfterWrite) {
    muxc::CheckBox chk;
    muxa::AutomationProperties::SetAutomationId(chk, winrt::to_hstring(automationId));
    chk.Content(winrt::box_value(label));
    chk.FontFamily(FontText());
    chk.FontSize(13.0);
    chk.IsChecked(((maskField >> bitIndex) & 1u) != 0u);

    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto chkWeak = winrt::make_weak(chk);
    auto handleToggle = [weak, chkWeak, &maskField, bitIndex, regValueName, after = std::move(onAfterWrite)](bool checked) {
        auto self = weak.lock();
        if (!self || self->m_syncing) {
            return;
        }
        const uint32_t bit = 1u << bitIndex;
        const uint32_t nextMask = checked ? (maskField | bit) : (maskField & ~bit);
        if (!sj_settings_write_dword(regValueName, nextMask)) {
            if (auto c = chkWeak.get()) {
                SyncGuard guard(self->m_syncing);
                c.IsChecked(((maskField >> bitIndex) & 1u) != 0u);
            }
            self->ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            return;
        }
        maskField = nextMask;
        if (after) {
            after();
        }
        self->UpdateDynamicControls();
    };

    chk.Checked([handleToggle](auto&&, auto&&) { handleToggle(true); });
    chk.Unchecked([handleToggle](auto&&, auto&&) { handleToggle(false); });
    return chk;
}

// docs/spec/keys-and-composition.md 4.1.5: stores a choice of a key-habit detail, or says why not. The page follows m_state.settings (UpdateDynamicControls runs
// after every combo), so a choice that is not stored goes back by itself.
void MainWindow::SetCtrlPunctMode(uint8_t choice) {
    auto& s = m_state.settings;
    if (!sj_settings_marks_reachable(s.key_scheme, s.layout, choice, s.backtick_key)) {
        ShowShuangpinError(L"無法關閉", kMarksRefused);
    } else if (sj_settings_write_ctrl_punct_mode(choice)) {
        s.ctrl_punct_mode = choice;
    } else {
        ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
    }
}

void MainWindow::SetBacktickKey(uint8_t choice) {
    auto& s = m_state.settings;
    if (!sj_settings_marks_reachable(s.key_scheme, s.layout, s.ctrl_punct_mode, choice)) {
        ShowShuangpinError(L"無法變更設定", kMarksRefused);
    } else if (sj_settings_write_backtick_key(choice, s.key_scheme)) {
        s.backtick_key = choice;
    } else {
        ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
    }
}

// After a new key habit or layout: when it leaves the everyday marks without a key, the backtick goes back to following the habit.
void MainWindow::KeepMarksReachable() {
    auto& s = m_state.settings;
    if (sj_settings_marks_reachable(s.key_scheme, s.layout, s.ctrl_punct_mode, s.backtick_key)) {
        return;
    }
    if (sj_settings_write_backtick_key(0, s.key_scheme)) {
        s.backtick_key = 0;
        ShowShuangpinError(L"已調整「按 ` 時」", L"這樣搭配會讓有些常用標點沒有對應的按鍵，已把「按 ` 時」改回跟隨按鍵習慣。");
    } else {
        ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
    }
}

mux::UIElement MainWindow::BuildPage0General() {
    auto& s = m_state.settings;

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"一般"));

    // Section: 鍵盤
    root.Children().Append(MakeSectionHeader(L"鍵盤"));
    root.Children().Append(MakeSettingCard(
        L"按鍵習慣",
        L"選擇注音與功能鍵的操作方式",
        MakeCheckedCombo(201, L"按鍵習慣", {L"Mac", L"微軟注音"}, s.key_scheme, [this, &s](int idx) -> std::optional<int> {
            const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 1));
            if (!sj_settings_write_dword("KeyScheme", next)) {
                return static_cast<int>(s.key_scheme);
            }
            s.key_scheme = next;
            KeepMarksReachable();
            return std::nullopt;
        })));
    root.Children().Append(MakeSettingCard(
        L"鍵盤排列",
        L"選擇注音、雙拼或拼音對應的實體鍵位",
        MakeCheckedCombo(202, L"鍵盤排列", {L"標準", L"倚天", L"雙拼", L"漢語拼音"}, s.layout, [this, &s](int idx) -> std::optional<int> {
            const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 3));
            if (!sj_settings_write_dword("Layout", next)) {
                return static_cast<int>(s.layout);
            }
            s.layout = next;
            KeepMarksReachable();
            return std::nullopt;
        })));
    {
        // SHUANGPIN-SCHEME-2: the Double Pinyin scheme card, shown only while the layout is 雙拼 (UpdateDynamicControls).
        std::weak_ptr<MainWindow> weak = weak_from_this();

        muxc::ComboBox spCombo;
        muxa::AutomationProperties::SetAutomationId(spCombo, L"216");
        muxa::AutomationProperties::SetName(spCombo, L"雙拼方案");
        spCombo.FontFamily(FontText());
        spCombo.MinWidth(160.0);
        spCombo.SelectionChanged([weak](winrt::Windows::Foundation::IInspectable const& sender, muxc::SelectionChangedEventArgs const&) {
            auto self = weak.lock();
            if (!self || self->m_syncing) {
                return;
            }
            auto& st = self->m_state.settings;
            auto combo = sender.as<muxc::ComboBox>();
            const int idx = combo.SelectedIndex();
            if (idx < 0 || idx > 2 || (idx == 2 && !st.shuangpin_custom_installed)) {
                return;
            }
            // Switching to 0 or 1 keeps the stored custom file and its name (the third item stays). The state follows only a written value.
            if (!sj_settings_write_dword("ShuangpinScheme", static_cast<uint32_t>(idx))) {
                // Same index RepopulateShuangpinCombo would pick for the unchanged state.
                const int keep = st.shuangpin_custom_installed ? std::clamp<int>(st.shuangpin_scheme, 0, 2) : (st.shuangpin_scheme == 1 ? 1 : 0);
                {
                    SyncGuard guard(self->m_syncing);
                    combo.SelectedIndex(keep);
                }
                self->ShowShuangpinError(L"無法變更雙拼方案", L"無法寫入設定。");
                return;
            }
            st.shuangpin_scheme = static_cast<uint8_t>(idx);
            self->UpdateDynamicControls();
        });
        m_ctrls.shuangpinCombo = spCombo;

        muxc::Button importBtn;
        muxa::AutomationProperties::SetAutomationId(importBtn, L"217");
        importBtn.Content(winrt::box_value(L"匯入自訂方案…"));
        importBtn.FontFamily(FontText());
        importBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->ImportShuangpinFile();
            }
        });

        muxc::Button resetBtn;
        muxa::AutomationProperties::SetAutomationId(resetBtn, L"218");
        resetBtn.Content(winrt::box_value(L"恢復預設"));
        resetBtn.FontFamily(FontText());
        resetBtn.Click([weak](auto&&, auto&&) {
            auto self = weak.lock();
            if (!self) {
                return;
            }
            const int32_t r = sj_settings_reset_shuangpin_scheme();
            const bool regOk = (r & SJ_SHUANGPIN_RESET_REGISTRY) != 0;
            const bool filesOk = (r & SJ_SHUANGPIN_RESET_FILES) != 0;
            auto& st = self->m_state.settings;
            if (regOk) {
                st.shuangpin_scheme = 0;
            }
            if (filesOk) {
                st.shuangpin_custom_installed = false;
                st.shuangpin_custom_name.reset();
            }
            // Files left behind keep the button enabled (and a still valid file keeps its combo item) so the user can retry.
            self->m_shuangpinResetIncomplete = !filesOk;
            self->RepopulateShuangpinCombo();
            self->UpdateDynamicControls();
            if (!regOk) {
                self->ShowShuangpinError(L"無法恢復預設", filesOk ? L"已刪除自訂方案檔，但無法寫入設定。"
                                                                  : L"無法寫入設定，雙拼方案沒有改變。");
            } else if (!filesOk) {
                self->ShowShuangpinError(L"無法完全恢復預設", L"已改回微軟雙拼，但自訂方案檔沒有全部刪除。可以再按一次「恢復預設」。");
            }
        });
        m_ctrls.shuangpinResetBtn = resetBtn;

        muxc::StackPanel rightStack;
        rightStack.Orientation(muxc::Orientation::Horizontal);
        rightStack.Spacing(8.0);
        rightStack.Children().Append(importBtn);
        rightStack.Children().Append(resetBtn);
        rightStack.Children().Append(spCombo);

        muxc::TextBlock spSubtitle{nullptr};
        auto spCard = MakeSettingCard(
            L"雙拼方案",
            L"支援匯入雙拼 JSON、INI、YAML 或善解 JSON 方案檔（上限 64 KiB）",
            rightStack,
            &spSubtitle);
        if (spSubtitle) {
            muxa::AutomationProperties::SetAutomationId(spSubtitle, L"219");
        }
        spCard.Visibility(s.layout == 2 ? mux::Visibility::Visible : mux::Visibility::Collapsed);
        m_ctrls.shuangpinCard = spCard;
        root.Children().Append(spCard);
        RepopulateShuangpinCombo();
    }
    {
        const bool pinyinLayout = (s.layout == 2 || s.layout == 3);
        const std::vector<std::wstring_view> initialItems = pinyinLayout
            ? std::vector<std::wstring_view>{L"蘋果", L"小麥", L"拼音／雙拼"}
            : std::vector<std::wstring_view>{L"蘋果", L"小麥"};
        const int initialIdx = (pinyinLayout && s.punct_layout == 3)
            ? 2
            : (s.punct_layout == 1 ? 1 : 0);
        auto punctCombo = MakeCheckedCombo(203, L"標點排列", initialItems, initialIdx, [&s](int idx) -> std::optional<int> {
            if (s.key_scheme == 1 && (s.shift_punct == 0 || s.layout > 1)) {
                return std::nullopt;
            }
            const bool isPinyin = (s.layout == 2 || s.layout == 3);
            const uint8_t next = static_cast<uint8_t>((isPinyin && idx == 2) ? 3 : (idx == 1 ? 1 : 0));
            if (!sj_settings_write_dword("PunctLayout", next)) {
                return (isPinyin && s.punct_layout == 3) ? 2 : (s.punct_layout == 1 ? 1 : 0);
            }
            s.punct_layout = next;
            return std::nullopt;
        });
        m_ctrls.punctLayoutCombo = punctCombo;
        m_ctrls.punctLayoutComboMode = -1;
        root.Children().Append(MakeSettingCard(
            L"標點排列",
            L"選擇全形標點符號的按鍵組合",
            punctCombo,
            &m_ctrls.punctSubtitle));
    }
    // docs/spec/keys-and-composition.md 4.1.5: the key-habit details. The item index is the stored value; the subtitles are UpdateDynamicControls's.
    {
        auto combo = MakeCombo(252, L"Shift＋符號", {kFollow, L"全形"}, s.shift_punct, [this](int idx) {
            const auto choice = static_cast<uint8_t>(std::clamp(idx, 0, 1));
            if (sj_settings_write_dword("ShiftPunct", choice)) {
                m_state.settings.shift_punct = choice;
            } else {
                ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            }
        });
        m_ctrls.shiftPunctCombo = combo;
        root.Children().Append(MakeSettingCard(L"Shift＋符號", L"", combo, &m_ctrls.shiftPunctSubtitle));
    }
    {
        auto combo = MakeCombo(247, L"用 Ctrl 打全形標點", {kFollow, L"開啟", L"關閉"}, s.ctrl_punct_mode, [this](int idx) {
            SetCtrlPunctMode(static_cast<uint8_t>(std::clamp(idx, 0, 2)));
        });
        m_ctrls.ctrlPunctCombo = combo;
        root.Children().Append(MakeSettingCard(L"用 Ctrl 打全形標點", L"", combo, &m_ctrls.ctrlPunctSubtitle));
    }
    {
        auto combo = MakeCombo(251, L"按 ` 時", {kFollow, L"輸入間隔號「·」", L"下一個鍵打全形", L"開啟特殊符號表"}, s.backtick_key, [this](int idx) {
            SetBacktickKey(static_cast<uint8_t>(std::clamp(idx, 0, 3)));
        });
        m_ctrls.backtickCombo = combo;
        root.Children().Append(MakeSettingCard(L"按 ` 時", L"", combo, &m_ctrls.backtickSubtitle));
    }
    {
        auto combo = MakeCombo(253, L"組字中按 Shift＋字母", {kFollow, L"插入大寫字母", L"開始打英文"}, s.shift_letter, [this](int idx) {
            const auto choice = static_cast<uint8_t>(std::clamp(idx, 0, 2));
            if (sj_settings_write_dword("ShiftLetter", choice)) {
                m_state.settings.shift_letter = choice;
            } else {
                ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            }
        });
        m_ctrls.shiftLetterCombo = combo;
        root.Children().Append(MakeSettingCard(L"組字中按 Shift＋字母", L"", combo, &m_ctrls.shiftLetterSubtitle));
    }
    {
        muxc::Button followBtn;
        muxa::AutomationProperties::SetAutomationId(followBtn, L"254");
        followBtn.Content(winrt::box_value(L"全部跟隨按鍵習慣"));
        followBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        followBtn.Click([weak](auto&&, auto&&) {
            auto self = weak.lock();
            if (!self) {
                return;
            }
            // Each value that was written shows, whether or not the others were.
            auto& st = self->m_state.settings;
            const bool a = sj_settings_write_dword("ShiftPunct", 0) != 0;
            const bool b = sj_settings_write_ctrl_punct_mode(0) != 0;
            const bool c = sj_settings_write_backtick_key(0, st.key_scheme) != 0;
            const bool d = sj_settings_write_dword("ShiftLetter", 0) != 0;
            if (a) st.shift_punct = 0;
            if (b) st.ctrl_punct_mode = 0;
            if (c) st.backtick_key = 0;
            if (d) st.shift_letter = 0;
            self->UpdateDynamicControls();
            if (!(a && b && c && d)) {
                self->ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            }
        });
        root.Children().Append(MakeSettingCard(L"以上四項", L"一次改回跟隨按鍵習慣", followBtn));
    }
    {
        auto spaceBehCombo = MakeCheckedCombo(
            248,
            L"空白鍵",
            {L"選字（原有規則）", L"句尾送出並加空格", L"插入空格"},
            s.space_behavior <= 2 ? static_cast<int>(s.space_behavior) : 0,
            [this](int idx) -> std::optional<int> {
                if (m_syncing || m_state.settings.layout == 2 || m_state.settings.layout == 3) {
                    return std::nullopt;
                }
                const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 2));
                if (!sj_settings_write_dword("SpaceBehavior", next)) {
                    return m_state.settings.space_behavior <= 2 ? static_cast<int>(m_state.settings.space_behavior) : 0;
                }
                m_state.settings.space_behavior = next;
                return std::nullopt;
            });
        m_ctrls.spaceBehaviorCombo = spaceBehCombo;

        root.Children().Append(MakeSettingCard(
            L"空白鍵",
            L"",
            spaceBehCombo,
            &m_ctrls.spaceBehaviorSubtitle));
    }
    {
        auto shiftEnterBinding = MakeCheckedBoolToggle(
            249,
            L"Shift + Enter 只確認組字",
            s.shift_enter_commit_only,
            "ShiftEnterCommitOnly");
        m_ctrls.shiftEnterCommitOnlyToggle = shiftEnterBinding;

        muxc::StackPanel rightPanel;
        rightPanel.Orientation(muxc::Orientation::Horizontal);
        rightPanel.Spacing(12.0);
        rightPanel.Children().Append(shiftEnterBinding.stateLabel);
        rightPanel.Children().Append(shiftEnterBinding.toggle);

        root.Children().Append(MakeSettingCard(
            L"Shift + Enter 只確認組字",
            L"",
            rightPanel,
            &m_ctrls.shiftEnterCommitOnlySubtitle));
    }
    {
        auto combo = MakeCombo(352, L"圈選加詞", {L"跟隨按鍵習慣（微軟注音是開）", L"開", L"關"}, s.user_word_marking, [this](int idx) {
            const auto choice = static_cast<uint8_t>(std::clamp(idx, 0, 2));
            if (sj_settings_write_dword("UserWordMarking", choice)) {
                m_state.settings.user_word_marking = choice;
            } else {
                ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
            }
        });
        m_ctrls.userWordMarkingCombo = combo;
        root.Children().Append(MakeSettingCard(L"圈選加詞", L"", combo, &m_ctrls.userWordMarkingSubtitle));
    }

    // Section: 半形符號
    root.Children().Append(MakeSectionHeader(L"半形符號"));
    {
        auto hpToggle = MakeCheckedBoolToggle(204, L"部分符號使用半形", s.half_punct, "HalfPunct");
        m_ctrls.halfPunctToggle = hpToggle;

        muxc::Button resetBtn;
        muxa::AutomationProperties::SetAutomationId(resetBtn, L"205");
        resetBtn.Content(winrt::box_value(L"恢復預設"));
        resetBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        resetBtn.Click([weak](auto&&, auto&&) {
            auto self = weak.lock();
            if (!self) {
                return;
            }
            const uint32_t defMask = self->m_state.settings.half_punct_default_mask;
            if (!sj_settings_write_dword("HalfPunctMask", defMask)) {
                self->ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
                return;
            }
            self->m_state.settings.half_punct_mask = defMask;
            {
                SyncGuard guard(self->m_syncing);
                for (auto const& [bit, chk] : self->m_ctrls.halfPunctChecks) {
                    chk.IsChecked(((defMask >> bit) & 1u) != 0u);
                }
            }
            self->UpdateDynamicControls();
        });
        m_ctrls.halfPunctResetBtn = resetBtn;

        muxc::StackPanel rightStack;
        rightStack.Orientation(muxc::Orientation::Horizontal);
        rightStack.Spacing(12.0);
        rightStack.Children().Append(resetBtn);
        rightStack.Children().Append(hpToggle.stateLabel);
        rightStack.Children().Append(hpToggle.toggle);

        root.Children().Append(MakeSettingCard(
            L"部分符號使用半形",
            L"勾選下列符號按鍵時改為直接輸出半形字元",
            rightStack));
    }

    // 3 subgroup cards (2-column grid each), collapsed by default inside an Expander
    {
        muxc::StackPanel allGroupsStack;
        allGroupsStack.Spacing(8.0);
        allGroupsStack.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

        constexpr std::array<std::wstring_view, 3> kGroupTitles{{
            L"程式與指令",
            L"括號與引號",
            L"中文句讀鍵位",
        }};
        for (uint8_t grp = 0; grp < 3; ++grp) {
            muxc::StackPanel grpStack;
            grpStack.Spacing(8.0);

            muxc::TextBlock grpHeader;
            grpHeader.Text(kGroupTitles[grp]);
            grpHeader.FontFamily(FontText());
            grpHeader.FontSize(13.0);
            grpHeader.FontWeight(mut::FontWeights::SemiBold());
            grpStack.Children().Append(grpHeader);

            muxc::Grid grid;
            muxc::ColumnDefinition col0;
            col0.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
            muxc::ColumnDefinition col1;
            col1.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
            grid.ColumnDefinitions().Append(col0);
            grid.ColumnDefinitions().Append(col1);

            int localIdx = 0;
            for (size_t i = 0; i < m_state.half_punct_items.size(); ++i) {
                auto const& item = m_state.half_punct_items[i];
                if (item.group != grp) {
                    continue;
                }
                const int row = localIdx / 2;
                const int col = localIdx % 2;
                if (col == 0) {
                    muxc::RowDefinition rd;
                    rd.Height(mux::GridLength{1.0, mux::GridUnitType::Auto});
                    grid.RowDefinitions().Append(rd);
                }
                auto chk = MakeBitCheckBox(
                    static_cast<uint32_t>(220 + i),
                    json::Utf8ToWide(item.label),
                    s.half_punct_mask,
                    item.bit,
                    "HalfPunctMask");
                chk.Margin({0.0, 2.0, 8.0, 2.0});
                muxc::Grid::SetRow(chk, row);
                muxc::Grid::SetColumn(chk, col);
                grid.Children().Append(chk);
                m_ctrls.halfPunctChecks.emplace_back(item.bit, chk);
                ++localIdx;
            }
            grpStack.Children().Append(grid);

            if (grp == 2) {
                muxc::TextBlock etenNote;
                muxa::AutomationProperties::SetAutomationId(etenNote, L"209");
                etenNote.Text(L"倚天排列下 '、= 為注音鍵，維持注音。");
                etenNote.FontFamily(FontText());
                etenNote.FontSize(12.0);
                etenNote.TextWrapping(mux::TextWrapping::Wrap);
                if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { etenNote.Foreground(br); }
                m_themedSubtitles.push_back(etenNote);
                m_ctrls.etenNote = etenNote;
                grpStack.Children().Append(etenNote);
            }

            allGroupsStack.Children().Append(MakeCard(grpStack));
        }

        muxc::Expander hpExpander;
        muxa::AutomationProperties::SetAutomationId(hpExpander, L"255");
        muxa::AutomationProperties::SetName(hpExpander, L"自訂半形符號清單");
        hpExpander.Header(winrt::box_value(L"自訂各按鍵的半形符號（27 項）"));
        hpExpander.FontFamily(FontText());
        hpExpander.HorizontalAlignment(mux::HorizontalAlignment::Stretch);
        hpExpander.HorizontalContentAlignment(mux::HorizontalAlignment::Stretch);
        hpExpander.IsExpanded(false);
        hpExpander.Content(allGroupsStack);
        root.Children().Append(hpExpander);
    }

    // Section: 聊天／書面
    root.Children().Append(MakeSectionHeader(L"聊天／書面"));
    root.Children().Append(MakeSettingCard(
        L"切換方式",
        L"選擇依目前應用程式自動切換或固定使用單一語言風格",
        MakeCheckedCombo(206, L"切換方式", {L"依 App 自動", L"一律聊天", L"一律書面"}, s.profile_mode, [&s](int idx) -> std::optional<int> {
            const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 2));
            if (!sj_settings_write_dword("ProfileMode", next)) {
                return static_cast<int>(s.profile_mode);
            }
            s.profile_mode = next;
            return std::nullopt;
        })));

    // Card: 個別設定的 App
    {
        muxc::StackPanel cardStack;
        cardStack.Spacing(10.0);

        muxc::TextBlock titleTb;
        titleTb.Text(L"個別設定的 App");
        titleTb.FontFamily(FontText());
        titleTb.FontSize(14.0);
        titleTb.FontWeight(mut::FontWeights::Normal());
        cardStack.Children().Append(titleTb);

        muxc::TextBlock subTb;
        subTb.Text(L"於「依 App 自動」時生效，最多 256 筆（可輸入或從目前執行中的程式挑選）");
        subTb.FontFamily(FontText());
        subTb.FontSize(12.0);
        subTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { subTb.Foreground(br); }
        m_themedSubtitles.push_back(subTb);
        cardStack.Children().Append(subTb);

        // Input row
        muxc::Grid inputGrid;
        inputGrid.ColumnSpacing(8.0);
        {
            muxc::ColumnDefinition c0;
            c0.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
            muxc::ColumnDefinition c1;
            c1.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
            muxc::ColumnDefinition c2;
            c2.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
            muxc::ColumnDefinition c3;
            c3.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
            inputGrid.ColumnDefinitions().Append(c0);
            inputGrid.ColumnDefinitions().Append(c1);
            inputGrid.ColumnDefinitions().Append(c2);
            inputGrid.ColumnDefinitions().Append(c3);
        }

        muxc::ComboBox inputCb;
        muxa::AutomationProperties::SetAutomationId(inputCb, L"210");
        muxa::AutomationProperties::SetName(inputCb, L"程式名稱");
        inputCb.IsEditable(true);
        inputCb.PlaceholderText(L"輸入程式名稱（如 notepad.exe）或挑選");
        inputCb.FontFamily(FontText());
        inputCb.HorizontalAlignment(mux::HorizontalAlignment::Stretch);
        for (auto const& app : m_state.running_apps) {
            inputCb.Items().Append(winrt::box_value(json::Utf8ToHstring(app)));
        }
        m_ctrls.appInputCombo = inputCb;
        muxc::Grid::SetColumn(inputCb, 0);

        muxc::ComboBox modeCb;
        muxa::AutomationProperties::SetAutomationId(modeCb, L"211");
        muxa::AutomationProperties::SetName(modeCb, L"風格");
        modeCb.FontFamily(FontText());
        modeCb.MinWidth(96.0);
        modeCb.Items().Append(winrt::box_value(L"聊天"));
        modeCb.Items().Append(winrt::box_value(L"書面"));
        modeCb.SelectedIndex(0);
        m_ctrls.appModeCombo = modeCb;
        muxc::Grid::SetColumn(modeCb, 1);

        std::weak_ptr<MainWindow> weak = weak_from_this();

        muxc::Button addBtn;
        muxa::AutomationProperties::SetAutomationId(addBtn, L"212");
        addBtn.Content(winrt::box_value(L"加入"));
        addBtn.FontFamily(FontText());
        TryApplyAccentButtonStyle(addBtn);
        addBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->AddAppProfile();
            }
        });
        muxc::Grid::SetColumn(addBtn, 2);

        muxc::Button refreshBtn;
        muxa::AutomationProperties::SetAutomationId(refreshBtn, L"214");
        refreshBtn.Content(winrt::box_value(L"重整"));
        refreshBtn.FontFamily(FontText());
        refreshBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->RefreshRunningApps();
            }
        });
        muxc::Grid::SetColumn(refreshBtn, 3);

        inputGrid.Children().Append(inputCb);
        inputGrid.Children().Append(modeCb);
        inputGrid.Children().Append(addBtn);
        inputGrid.Children().Append(refreshBtn);
        cardStack.Children().Append(inputGrid);

        muxc::TextBlock hintTb;
        muxa::AutomationProperties::SetAutomationId(hintTb, L"215");
        hintTb.FontFamily(FontText());
        hintTb.FontSize(12.0);
        hintTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto errBrush = ThemeBrush(L"SystemFillColorCriticalBrush")) {
            hintTb.Foreground(errBrush);
        } else {
            hintTb.Foreground(muxm::SolidColorBrush(winrt::Windows::UI::Color{255, 196, 43, 28}));
        }
        hintTb.Visibility(mux::Visibility::Collapsed);
        m_ctrls.appHint = hintTb;
        cardStack.Children().Append(hintTb);

        muxc::ListView lv;
        muxa::AutomationProperties::SetAutomationId(lv, L"207");
        muxa::AutomationProperties::SetName(lv, L"已設定的 App 清單");
        lv.SelectionMode(muxc::ListViewSelectionMode::Single);
        lv.Height(156.0);
        if (auto br = ThemeBrush(L"CardStrokeColorDefaultBrush")) { lv.BorderBrush(br); }
        lv.BorderThickness({1.0, 1.0, 1.0, 1.0});
        lv.CornerRadius({4.0, 4.0, 4.0, 4.0});
        lv.DoubleTapped([weak](auto&&, mux::Input::DoubleTappedRoutedEventArgs const&) {
            if (auto self = weak.lock()) {
                self->ToggleSelectedAppProfile();
            }
        });
        m_ctrls.appList = lv;
        RepopulateAppProfiles();
        cardStack.Children().Append(lv);

        muxc::StackPanel btnRow;
        btnRow.Orientation(muxc::Orientation::Horizontal);
        btnRow.Spacing(8.0);

        muxc::Button toggleBtn;
        muxa::AutomationProperties::SetAutomationId(toggleBtn, L"213");
        toggleBtn.Content(winrt::box_value(L"切換聊天／書面"));
        toggleBtn.FontFamily(FontText());
        toggleBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->ToggleSelectedAppProfile();
            }
        });
        m_ctrls.appToggleBtn = toggleBtn;

        muxc::Button removeBtn;
        muxa::AutomationProperties::SetAutomationId(removeBtn, L"208");
        removeBtn.Content(winrt::box_value(L"移除選取的 App"));
        removeBtn.FontFamily(FontText());
        removeBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->RemoveSelectedAppProfile();
            }
        });
        m_ctrls.appRemoveBtn = removeBtn;

        btnRow.Children().Append(toggleBtn);
        btnRow.Children().Append(removeBtn);
        cardStack.Children().Append(btnRow);

        root.Children().Append(MakeCard(cardStack));
    }

    // MEM-MODE-SWITCH-1: registry `AssetMode` (0 memory first, the default; 1 speed first); the host rebuilds its engine on a change.
    root.Children().Append(MakeBoolToggleCard(
        L"速度優先",
        L"開啟後，詞庫與模型檔在輸入法執行期間留在記憶體裡；關閉時用到才讀取。切換後輸入法會重新載入。",
        250,  // 220–246 are the half-width punctuation checkboxes on this page.
        s.asset_mode_speed,
        "AssetMode"));

    return root;
}

void MainWindow::RepopulateAppProfiles(std::optional<std::string_view> selectName) {
    if (!m_ctrls.appList) {
        return;
    }
    SyncGuard guard(m_syncing);
    m_ctrls.appList.Items().Clear();
    int selectIdx = -1;
    auto const& list = m_state.settings.app_profiles;
    for (size_t i = 0; i < list.size(); ++i) {
        auto const& entry = list[i];
        std::wstring text = json::Utf8ToWide(entry.name);
        text += (entry.mode == 0) ? L"  ·  聊天" : L"  ·  書面";
        muxc::ListViewItem lvi;
        lvi.Content(winrt::box_value(text));
        lvi.FontFamily(FontText());
        lvi.FontSize(13.0);
        m_ctrls.appList.Items().Append(lvi);
        if (selectName && entry.name == *selectName) {
            selectIdx = static_cast<int>(i);
        }
    }
    if (selectIdx >= 0) {
        m_ctrls.appList.SelectedIndex(selectIdx);
    }
}

void MainWindow::AddAppProfile() {
    if (!m_ctrls.appInputCombo || !m_ctrls.appModeCombo || !m_ctrls.appHint) {
        return;
    }
    const std::string raw = json::WideToUtf8(m_ctrls.appInputCombo.Text());
    const int modeIdx = m_ctrls.appModeCombo.SelectedIndex();
    const uint32_t mode = (modeIdx == 1) ? 1u : 0u;

    char* sanitizedRaw = nullptr;
    char* errRaw = nullptr;
    const int32_t ok = sj_settings_upsert_app_profile(raw.c_str(), mode, &sanitizedRaw, &errRaw);
    FfiString sanitized(sanitizedRaw);
    FfiString errMsg(errRaw);

    if (!ok) {
        m_ctrls.appHint.Text(
            errMsg.ptr ? json::Utf8ToHstring(errMsg.View()) : winrt::hstring(L"寫入設定失敗。"));
        m_ctrls.appHint.Visibility(mux::Visibility::Visible);
        return;
    }

    const std::string clean(sanitized.View());
    auto& profiles = m_state.settings.app_profiles;
    auto it = std::find_if(profiles.begin(), profiles.end(), [&clean](AppProfileEntry const& e) {
        return e.name == clean;
    });
    if (it != profiles.end()) {
        it->mode = static_cast<uint8_t>(mode);
    } else {
        profiles.push_back(AppProfileEntry{clean, static_cast<uint8_t>(mode)});
        std::sort(profiles.begin(), profiles.end(), [](AppProfileEntry const& a, AppProfileEntry const& b) {
            return a.name < b.name;
        });
    }

    RepopulateAppProfiles(clean);
    {
        SyncGuard guard(m_syncing);
        m_ctrls.appInputCombo.SelectedIndex(-1);
        m_ctrls.appInputCombo.Text(L"");
    }
    m_ctrls.appHint.Text(L"");
    m_ctrls.appHint.Visibility(mux::Visibility::Collapsed);
    UpdateDynamicControls();
}

void MainWindow::ToggleSelectedAppProfile() {
    if (!m_ctrls.appList || !m_ctrls.appHint) {
        return;
    }
    const int idx = m_ctrls.appList.SelectedIndex();
    auto& profiles = m_state.settings.app_profiles;
    if (idx < 0 || static_cast<size_t>(idx) >= profiles.size()) {
        return;
    }
    auto& entry = profiles[static_cast<size_t>(idx)];
    const uint32_t nextMode = (entry.mode == 0) ? 1u : 0u;

    char* errRaw = nullptr;
    const int32_t ok = sj_settings_upsert_app_profile(entry.name.c_str(), nextMode, nullptr, &errRaw);
    FfiString errMsg(errRaw);
    if (!ok) {
        m_ctrls.appHint.Text(
            errMsg.ptr ? json::Utf8ToHstring(errMsg.View()) : winrt::hstring(L"寫入設定失敗。"));
        m_ctrls.appHint.Visibility(mux::Visibility::Visible);
        return;
    }
    entry.mode = static_cast<uint8_t>(nextMode);
    const std::string keepName = entry.name;
    RepopulateAppProfiles(keepName);
    m_ctrls.appHint.Text(L"");
    m_ctrls.appHint.Visibility(mux::Visibility::Collapsed);
    UpdateDynamicControls();
}

void MainWindow::RemoveSelectedAppProfile() {
    if (!m_ctrls.appList || !m_ctrls.appHint) {
        return;
    }
    const int idx = m_ctrls.appList.SelectedIndex();
    auto& profiles = m_state.settings.app_profiles;
    if (idx < 0 || static_cast<size_t>(idx) >= profiles.size()) {
        return;
    }
    const std::string target = profiles[static_cast<size_t>(idx)].name;
    if (!sj_settings_delete_app_profile(target.c_str())) {
        m_ctrls.appHint.Text(L"移除失敗，請稍後再試。");
        m_ctrls.appHint.Visibility(mux::Visibility::Visible);
        return;
    }
    profiles.erase(profiles.begin() + idx);
    RepopulateAppProfiles();
    m_ctrls.appHint.Text(L"");
    m_ctrls.appHint.Visibility(mux::Visibility::Collapsed);
    UpdateDynamicControls();
}

void MainWindow::RefreshRunningApps() {
    m_state.running_apps = FetchRunningApps();
    if (!m_ctrls.appInputCombo) {
        return;
    }
    SyncGuard guard(m_syncing);
    const winrt::hstring currentText = m_ctrls.appInputCombo.Text();
    m_ctrls.appInputCombo.Items().Clear();
    for (auto const& app : m_state.running_apps) {
        m_ctrls.appInputCombo.Items().Append(winrt::box_value(json::Utf8ToHstring(app)));
    }
    m_ctrls.appInputCombo.Text(currentText);
}

mux::UIElement MainWindow::BuildPage1Candidates() {
    auto& s = m_state.settings;

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"選字"));

    // Section: 智慧輸入與預測
    root.Children().Append(MakeSectionHeader(L"智慧輸入與預測"));
    {
        auto candFwdBinding = MakeCheckedBoolToggle(
            329,
            L"從游標右側選字",
            s.candidate_forward,
            "CandidateForward");
        m_ctrls.candidateForwardToggle = candFwdBinding;

        muxc::StackPanel rightPanel;
        rightPanel.Orientation(muxc::Orientation::Horizontal);
        rightPanel.Spacing(12.0);
        rightPanel.Children().Append(candFwdBinding.stateLabel);
        rightPanel.Children().Append(candFwdBinding.toggle);

        root.Children().Append(MakeSettingCard(
            L"從游標右側選字",
            L"",
            rightPanel,
            &m_ctrls.candidateForwardSubtitle));
    }
    {
        auto selKeysCombo = MakeCombo(338, L"選字鍵", {L"1 2 3 4 5 6 7 8 9", L"A S D F G H J K L"}, s.selection_keys, [this](int idx) {
            if (m_syncing || m_state.settings.layout == 2 || m_state.settings.layout == 3) {
                return;
            }
            const auto choice = static_cast<uint8_t>(std::clamp(idx, 0, 1));
            if (sj_settings_write_dword("SelectionKeys", choice)) {
                m_state.settings.selection_keys = choice;
                return;
            }
            {
                SyncGuard guard(m_syncing);
                m_ctrls.selectionKeysCombo.SelectedIndex(m_state.settings.selection_keys);
            }
            ShowShuangpinError(L"無法變更設定", L"無法寫入設定。");
        });
        m_ctrls.selectionKeysCombo = selKeysCombo;

        root.Children().Append(MakeSettingCard(
            L"選字鍵",
            L"",
            selKeysCombo,
            &m_ctrls.selectionKeysSubtitle));
    }
    root.Children().Append(MakeBoolToggleCard(
        L"即時預測",
        L"打字過程中於候選列即時顯示後續詞彙預測",
        301,
        s.prediction,
        "Prediction"));
    root.Children().Append(MakeBoolToggleCard(
        L"在瀏覽器裡，第一個字不顯示預測",
        L"在 Chrome、Edge、Firefox 等瀏覽器裡，第一個字不顯示預測列（避免部分版本把預測列擺到視窗左上角）；開啟「可省略韻母」時不作用。",
        302,
        s.browser_first_syllable,
        "BrowserFirstSyllable",
        &m_ctrls.browserFirstToggle));

    // Card: 可省略韻母 + divider + examples + try box (327)
    {
        auto abbrevBinding = MakeCheckedBoolToggle(
            303,
            L"可省略韻母",
            s.abbreviation,
            "Abbreviation");
        m_ctrls.abbrevToggle = abbrevBinding;

        muxc::StackPanel cardStack;
        cardStack.Spacing(10.0);

        muxc::Grid topGrid;
        {
            muxc::ColumnDefinition c0;
            c0.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
            muxc::ColumnDefinition c1;
            c1.Width(mux::GridLength{1.0, mux::GridUnitType::Auto});
            topGrid.ColumnDefinitions().Append(c0);
            topGrid.ColumnDefinitions().Append(c1);
        }
        muxc::StackPanel leftText;
        leftText.Spacing(2.0);
        leftText.Margin({0.0, 0.0, 16.0, 0.0});
        muxc::TextBlock tTb;
        tTb.Text(L"可省略韻母");
        tTb.FontFamily(FontText());
        tTb.FontSize(14.0);
        tTb.FontWeight(mut::FontWeights::Normal());
        muxc::TextBlock sTb;
        sTb.Text(L"只打聲母、不打聲調也能從預測列選詞；開著時中英混打不作用。");
        sTb.FontFamily(FontText());
        sTb.FontSize(12.0);
        sTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { sTb.Foreground(br); }
        m_themedSubtitles.push_back(sTb);
        leftText.Children().Append(tTb);
        leftText.Children().Append(sTb);
        muxc::Grid::SetColumn(leftText, 0);

        muxc::StackPanel rightStack;
        rightStack.Orientation(muxc::Orientation::Horizontal);
        rightStack.Spacing(12.0);
        rightStack.VerticalAlignment(mux::VerticalAlignment::Center);
        rightStack.Children().Append(abbrevBinding.stateLabel);
        rightStack.Children().Append(abbrevBinding.toggle);
        muxc::Grid::SetColumn(rightStack, 1);

        topGrid.Children().Append(leftText);
        topGrid.Children().Append(rightStack);
        cardStack.Children().Append(topGrid);

        muxc::Border divider;
        divider.Height(1.0);
        if (auto br = ThemeBrush(L"CardStrokeColorDefaultBrush")) { divider.Background(br); }
        m_themedDividers.push_back(divider);
        cardStack.Children().Append(divider);

        muxc::TextBlock exTb;
        exTb.Text(L"範例：ㄇ ㄊ → 明天　｜　ㄇ ㄅ ㄈ → 沒辦法　｜　ㄗㄨㄟ ㄐㄧㄣ → 最近");
        exTb.FontFamily(FontText());
        exTb.FontSize(12.0);
        exTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { exTb.Foreground(br); }
        m_themedSubtitles.push_back(exTb);
        cardStack.Children().Append(exTb);

        muxc::TextBox tryBox;
        muxa::AutomationProperties::SetAutomationId(tryBox, L"327");
        muxa::AutomationProperties::SetName(tryBox, L"在這裡試打");
        tryBox.PlaceholderText(L"在這裡試打");
        tryBox.FontFamily(FontText());
        cardStack.Children().Append(tryBox);

        root.Children().Append(MakeCard(cardStack));
    }

    // Section: 中英混打與切換
    root.Children().Append(MakeSectionHeader(L"中英混打與切換"));
    root.Children().Append(MakeBoolToggleCard(
        L"中英混打",
        L"無需切換輸入法即可直接輸入常用英文單字（僅標準排列支援）",
        304,
        s.english,
        "English",
        &m_ctrls.englishToggle));
    {
        auto rawPreeditBinding = MakeCheckedBoolToggle(
            330,
            L"未完成音節顯示原始按鍵",
            s.english_raw_preedit,
            "EnglishRawPreedit");
        m_ctrls.engRawPreeditToggle = rawPreeditBinding;

        muxc::StackPanel rightPanel;
        rightPanel.Orientation(muxc::Orientation::Horizontal);
        rightPanel.Spacing(12.0);
        rightPanel.Children().Append(rawPreeditBinding.stateLabel);
        rightPanel.Children().Append(rawPreeditBinding.toggle);

        root.Children().Append(MakeSettingCard(
            L"未完成音節顯示原始按鍵",
            L"",
            rightPanel,
            &m_ctrls.engRawPreeditSubtitle));
    }
    {
        auto lowerFirstBinding = MakeCheckedBoolToggle(
            337,
            L"Shift＋字母開始的英文，首字母用小寫",
            s.english_lower_first,
            "EnglishLowerFirst");
        m_ctrls.engLowerFirstToggle = lowerFirstBinding;

        muxc::StackPanel rightPanel;
        rightPanel.Orientation(muxc::Orientation::Horizontal);
        rightPanel.Spacing(12.0);
        rightPanel.Children().Append(lowerFirstBinding.stateLabel);
        rightPanel.Children().Append(lowerFirstBinding.toggle);

        root.Children().Append(MakeSettingCard(
            L"Shift＋字母開始的英文，首字母用小寫",
            L"",
            rightPanel,
            &m_ctrls.engLowerFirstSubtitle));
    }
    root.Children().Append(MakeBoolToggleCard(
        L"依按鍵順序判斷英文",
        L"依實際鍵盤順序辨識英文拼字",
        306,
        s.english_key_order,
        "EnglishKeyOrder",
        &m_ctrls.engKeyOrderToggle));
    root.Children().Append(MakeBoolToggleCard(
        L"快打時鍵序顛倒不當英文",
        L"避免快速連打注音時因按鍵重疊誤判為英文",
        305,
        s.english_reversal_guard,
        "EnglishReversalGuard",
        &m_ctrls.engRevGuardToggle));
    root.Children().Append(MakeBoolToggleCard(
        L"重複打同一個位置算英文",
        L"在同一組聲韻位置重複按鍵時視為英文輸入",
        307,
        s.english_overwrite,
        "EnglishOverwrite",
        &m_ctrls.engOverwriteToggle));
    {
        ToggleBinding shiftBinding;
        root.Children().Append(MakeBoolToggleCard(
            L"單按 Shift 切換中英",
            L"按下並放開 Shift（中間不按其他鍵）切換目前視窗的中英模式；與工作列「解／英」圖示及 Ctrl+Space 同步。預設開啟。",
            308,
            s.shift_toggle,
            "ShiftToggle",
            &shiftBinding));
        m_ctrls.shiftToggle = shiftBinding.toggle;
    }
    {
        auto shiftSideCombo = MakeCheckedCombo(
            309,
            L"Shift 鍵位置",
            {L"兩側皆可", L"右 Shift", L"左 Shift"},
            s.shift_side,
            [&s](int idx) -> std::optional<int> {
                const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 2));
                if (!sj_settings_write_dword("ShiftSide", next)) {
                    return static_cast<int>(s.shift_side);
                }
                s.shift_side = next;
                return std::nullopt;
            });
        m_ctrls.shiftSide = shiftSideCombo;
        root.Children().Append(MakeSettingCard(
            L"Shift 鍵位置",
            L"若與系統或其他工具的左 Shift 衝突，可改選僅用右 Shift。",
            shiftSideCombo));
    }
    {
        wchar_t const* noteText =
            L"提示：若與 Windows 系統或第三方工具的 Shift 快速鍵衝突，可改選「右 Shift」，或至「Windows 設定 → 時間與語言 → 輸入 → 進階鍵盤設定 → 輸入語言快速鍵」調整。";
        if (m_state.win_shift_hotkey_mode == "alt_shift") {
            noteText =
                L"偵測到 Windows 目前啟用「左 Alt+Shift」切換輸入語言／配置。若單按 Shift 仍誤觸系統切換，可上方改選「右 Shift」，或至「Windows 設定 → 時間與語言 → 輸入 → 進階鍵盤設定 → 輸入語言快速鍵」關閉或更改系統熱鍵。";
        } else if (m_state.win_shift_hotkey_mode == "ctrl_shift") {
            noteText =
                L"偵測到 Windows 目前啟用「Ctrl+Shift」切換輸入語言／配置。若使用時誤觸系統切換，可上方改選「右 Shift」，或至「Windows 設定 → 時間與語言 → 輸入 → 進階鍵盤設定 → 輸入語言快速鍵」關閉或更改系統熱鍵。";
        } else if (m_state.win_shift_hotkey_mode == "both") {
            noteText =
                L"偵測到 Windows 目前啟用「左 Alt+Shift」與「Ctrl+Shift」切換輸入語言／配置。若誤觸系統切換，可上方改選「右 Shift」，或至「Windows 設定 → 時間與語言 → 輸入 → 進階鍵盤設定 → 輸入語言快速鍵」關閉或更改系統熱鍵。";
        }
        muxc::TextBlock shiftNote;
        muxa::AutomationProperties::SetAutomationId(shiftNote, L"328");
        shiftNote.Text(noteText);
        shiftNote.FontFamily(FontText());
        shiftNote.FontSize(12.0);
        shiftNote.TextWrapping(mux::TextWrapping::Wrap);
        shiftNote.Margin({4.0, 0.0, 4.0, 2.0});
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) {
            shiftNote.Foreground(br);
        }
        m_themedSubtitles.push_back(shiftNote);
        m_ctrls.shiftConflictNote = shiftNote;
        root.Children().Append(shiftNote);
    }
    root.Children().Append(MakeBoolToggleCard(
        L"中英文之間自動加空格",
        L"送出混合中英文句子時自動補上空白分隔",
        310,
        s.cjk_spacing,
        "CjkSpacing"));
    root.Children().Append(MakeBoolToggleCard(
        L"簡體中文輸出",
        L"送出文字時以 OpenCC 詞組表轉成簡體中文（快捷鍵 Ctrl+Alt+G）；組字、候選字與選字記憶維持繁體。",
        334,
        s.simplified_output,
        "SimplifiedOutput"));

    // Section: 候選詞排序與語意
    root.Children().Append(MakeSectionHeader(L"候選詞排序與語意"));
    root.Children().Append(MakeBoolToggleCard(
        L"避免把敏感字詞排在前面",
        L"降低不雅或敏感詞彙在預設候選中的排序",
        311,
        s.demote_sensitive,
        "DemoteSensitive"));
    root.Children().Append(MakeBoolToggleCard(
        L"語意校正",
        L"依前後文語意重新排序候選詞",
        312,
        s.rerank,
        "Rerank",
        &m_ctrls.rerankToggle));
    {
        auto combo = MakeCheckedCombo(
            313,
            L"語意校正強度",
            {L"保守", L"標準", L"積極"},
            s.rerank_level,
            [&s](int idx) -> std::optional<int> {
                const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 2));
                if (!sj_settings_write_dword("RerankLevel", next)) {
                    return static_cast<int>(s.rerank_level);
                }
                s.rerank_level = next;
                return std::nullopt;
            });
        m_ctrls.rerankLevelCombo = combo;
        root.Children().Append(MakeSettingCard(
            L"語意校正強度",
            L"調整語意模型介入候選排序的幅度",
            combo));
    }

    // Section: 詞包
    root.Children().Append(MakeSectionHeader(L"詞包"));
    {
        std::wstring acgSub = L"擴充作品名稱、角色與 ACG 常用詞彙";
        if (m_state.acg_date && !m_state.acg_date->empty()) {
            acgSub = L"資料更新至 " + json::Utf8ToWide(*m_state.acg_date) + L"（維基百科）";
        }
        auto acgBinding = MakeCheckedBoolToggle(314, L"動漫與遊戲詞", s.pack_acg, "PackAcg");
        muxc::StackPanel rightStack;
        rightStack.Orientation(muxc::Orientation::Horizontal);
        rightStack.Spacing(12.0);
        rightStack.Children().Append(acgBinding.stateLabel);
        rightStack.Children().Append(acgBinding.toggle);
        muxc::TextBlock acgSubTb;
        root.Children().Append(MakeSettingCard(L"動漫與遊戲詞", acgSub, rightStack, &acgSubTb));
        if (m_state.acg_date && !m_state.acg_date->empty()) {
            muxa::AutomationProperties::SetAutomationId(acgSubTb, L"319");
        }
    }
    root.Children().Append(MakeBoolToggleCard(L"經典台詞", L"收錄常見影劇、動漫與網路名言句型", 315, s.pack_quotes, "PackQuotes"));
    root.Children().Append(MakeBoolToggleCard(L"資訊與 AI 詞", L"收錄程式開發、雲端與人工智慧專有名詞", 316, s.pack_it, "PackIt"));
    root.Children().Append(MakeBoolToggleCard(L"美妝與保養詞", L"收錄彩妝、保養品與成分常見詞彙", 318, s.pack_beauty, "PackBeauty"));
    root.Children().Append(MakeBoolToggleCard(L"迷因與實況用語", L"收錄網路社群與實況常見用語", 317, s.pack_meme, "PackMeme"));
    root.Children().Append(MakeBoolToggleCard(L"醫學與藥品詞", L"收錄常見疾病、醫療術語與藥品名稱", 331, s.pack_medical, "PackMedical"));
    root.Children().Append(MakeBoolToggleCard(L"法律與法規詞", L"收錄臺灣現行法規名稱與常見法律用語", 332, s.pack_legal, "PackLegal"));
    root.Children().Append(MakeBoolToggleCard(L"命理與占星詞", L"收錄紫微斗數、八字、易經、西洋占星與塔羅常用詞", 333, s.pack_astro, "PackAstro"));
    root.Children().Append(MakeBoolToggleCard(L"動畫迷因台詞", L"收錄 MyGO、海綿寶寶等社群投稿迷因與動畫台詞", 335, s.pack_acgmeme, "PackAcgmeme"));

    // Section: 模糊輸入
    root.Children().Append(MakeSectionHeader(L"模糊輸入"));
    {
        constexpr std::array<std::wstring_view, 6> kFuzzyLabels{{
            L"ㄣ／ㄥ",
            L"ㄓ／ㄗ",
            L"ㄔ／ㄘ",
            L"ㄕ／ㄙ",
            L"鄰鍵打錯",
            L"單一注音打錯",
        }};
        muxc::Grid grid;
        muxc::ColumnDefinition col0;
        col0.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
        muxc::ColumnDefinition col1;
        col1.Width(mux::GridLength{1.0, mux::GridUnitType::Star});
        grid.ColumnDefinitions().Append(col0);
        grid.ColumnDefinitions().Append(col1);

        for (uint8_t bit = 0; bit < 6; ++bit) {
            const int row = bit / 2;
            const int col = bit % 2;
            if (col == 0) {
                muxc::RowDefinition rd;
                rd.Height(mux::GridLength{1.0, mux::GridUnitType::Auto});
                grid.RowDefinitions().Append(rd);
            }
            auto chk = MakeBitCheckBox(
                static_cast<uint32_t>(320 + bit),
                kFuzzyLabels[bit],
                s.fuzzy_flags,
                bit,
                "FuzzyFlags");
            chk.Margin({0.0, 2.0, 8.0, 2.0});
            muxc::Grid::SetRow(chk, row);
            muxc::Grid::SetColumn(chk, col);
            grid.Children().Append(chk);
            if (bit < 4) {
                m_ctrls.fuzzySoundChecks[bit] = chk;
            } else if (bit == 4) {
                m_ctrls.fuzzyAdjacentCheck = chk;
            } else if (bit == 5) {
                m_ctrls.fuzzyOneSymCheck = chk;
            }
        }
        root.Children().Append(MakeCard(grid));
    }
    root.Children().Append(MakeBoolToggleCard(
        L"變調與口語讀音",
        L"容許常見口語讀音與三聲變調",
        326,
        s.tone3_sandhi,
        "Tone3Sandhi"));

    return root;
}

mux::UIElement MainWindow::BuildPage2Appearance() {
    auto& s = m_state.settings;

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"外觀"));

    root.Children().Append(MakeSettingCard(
        L"候選窗方向",
        L"設定候選字詞列表的排列方向",
        MakeCheckedCombo(401, L"候選窗方向", {L"橫排", L"直排"}, s.candidate_vertical ? 1 : 0, [&s](int idx) -> std::optional<int> {
            const bool next = (idx == 1);
            if (!sj_settings_write_dword("CandidateVertical", next ? 1u : 0u)) {
                return s.candidate_vertical ? 1 : 0;
            }
            s.candidate_vertical = next;
            return std::nullopt;
        })));

    root.Children().Append(MakeSettingCard(
        L"候選窗字體大小",
        L"調整候選字詞列表與預測列的文字及版面大小",
        MakeCheckedCombo(402, L"候選窗字體大小", {L"標準", L"偏大", L"特大"}, s.candidate_size <= 2 ? static_cast<int>(s.candidate_size) : 0, [&s](int idx) -> std::optional<int> {
            const auto next = static_cast<uint8_t>(std::clamp(idx, 0, 2));
            if (!sj_settings_write_dword("CandidateSize", next)) {
                return s.candidate_size <= 2 ? static_cast<int>(s.candidate_size) : 0;
            }
            s.candidate_size = next;
            return std::nullopt;
        })));

    {
        muxc::TextBlock themeNote;
        themeNote.Text(L"Windows 版候選窗採純色淺／深主題，自動跟隨系統外觀。");
        themeNote.FontFamily(FontText());
        themeNote.FontSize(12.0);
        themeNote.TextWrapping(mux::TextWrapping::Wrap);
        themeNote.Margin({4.0, 8.0, 4.0, 0.0});
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { themeNote.Foreground(br); }
        m_themedSubtitles.push_back(themeNote);
        root.Children().Append(themeNote);
    }

    return root;
}

mux::UIElement MainWindow::BuildPage3Memory() {
    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"選字記憶"));

    // Card: 目前狀態
    {
        muxc::StackPanel cardStack;
        cardStack.Spacing(4.0);
        muxc::TextBlock hdr;
        hdr.Text(L"目前狀態");
        hdr.FontFamily(FontText());
        hdr.FontSize(14.0);
        hdr.FontWeight(mut::FontWeights::Normal());
        cardStack.Children().Append(hdr);

        muxc::TextBlock statusTb;
        muxa::AutomationProperties::SetAutomationId(statusTb, L"501");
        statusTb.Text(json::Utf8ToHstring(m_state.host.memory_status_text));
        statusTb.FontFamily(FontText());
        statusTb.FontSize(12.0);
        statusTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { statusTb.Foreground(br); }
        m_themedSubtitles.push_back(statusTb);
        m_ctrls.memoryStatus = statusTb;
        cardStack.Children().Append(statusTb);

        root.Children().Append(MakeCard(cardStack));
    }

    // Card: 自訂詞. RefreshUserWords puts the number of words here.
    {
        muxc::Button manageBtn;
        muxa::AutomationProperties::SetAutomationId(manageBtn, L"340");
        manageBtn.Content(winrt::box_value(L"管理…"));
        manageBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        manageBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->SelectPage(kUserWordsPage);
            }
        });

        root.Children().Append(MakeSettingCard(L"自訂詞", L"", manageBtn, &m_ctrls.userWordsSummary));
        muxa::AutomationProperties::SetAutomationId(m_ctrls.userWordsSummary, L"341");
    }

    // Card: 詞彙排序查詢
    {
        muxc::Button inspectBtn;
        muxa::AutomationProperties::SetAutomationId(inspectBtn, L"363");
        inspectBtn.Content(winrt::box_value(L"詞彙排序查詢…"));
        inspectBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        inspectBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->SelectPage(kInspectPage);
            }
        });
        root.Children().Append(MakeSettingCard(L"同音詞的排序", L"查一個詞或讀音有哪些同音詞、怎麼排，以及為什麼。只能看，不會改變任何東西。", inspectBtn));
    }

    // Card: 清除選字記憶
    {
        muxc::Button clearBtn;
        muxa::AutomationProperties::SetAutomationId(clearBtn, L"502");
        clearBtn.Content(winrt::box_value(L"清除選字記憶…"));
        clearBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        clearBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->RunClearLearningFlow();
            }
        });

        root.Children().Append(MakeSettingCard(
            L"清除選字記憶",
            L"選字記憶僅存放於本機使用者目錄（%LOCALAPPDATA%），不會漫遊或上傳；清除不會影響 Windows 備份或陰影複製中的歷史副本。",
            clearBtn));
    }

    return root;
}

void MainWindow::RepopulateShuangpinCombo() {
    if (!m_ctrls.shuangpinCombo) {
        return;
    }
    auto const& s = m_state.settings;
    SyncGuard guard(m_syncing);
    auto items = m_ctrls.shuangpinCombo.Items();
    items.Clear();
    items.Append(winrt::box_value(L"微軟雙拼（預設）"));
    items.Append(winrt::box_value(L"國標雙拼"));
    if (s.shuangpin_custom_installed) {
        std::wstring label;
        if (s.shuangpin_custom_name && !s.shuangpin_custom_name->empty()) {
            label = L"自訂（";
            label += json::Utf8ToWide(*s.shuangpin_custom_name);
            label += L"）";
        } else {
            label = L"自訂方案";
        }
        items.Append(winrt::box_value(winrt::hstring(label)));
        m_ctrls.shuangpinCombo.SelectedIndex(std::clamp<int>(s.shuangpin_scheme, 0, 2));
    } else {
        // No stored file: there is no third item, so index 2 would throw E_INVALIDARG; a custom setting shows Microsoft (the host's fallback).
        m_ctrls.shuangpinCombo.SelectedIndex(s.shuangpin_scheme == 1 ? 1 : 0);
    }
}

void MainWindow::ImportShuangpinFile() {
    if (m_importingShuangpin || m_dialogOpen || !m_hwnd) {
        return;
    }
    m_importingShuangpin = true;
    struct ImportingFlag {
        bool& flag;
        ~ImportingFlag() { flag = false; }
    } importing{m_importingShuangpin};

    // Only a cancelled picker returns silently; every other failure shows a fixed text (never a path or an HRESULT).
    const COMDLG_FILTERSPEC filters[] = {
        {L"雙拼方案（*.json、*.ini、*.yaml、*.yml）", L"*.json;*.ini;*.yaml;*.yml"},
        {L"所有檔案", L"*.*"},
    };
    CoTaskPath path;
    const Picked picked = PickFile(m_hwnd, L"匯入雙拼方案", filters, static_cast<UINT>(std::size(filters)), path);
    if (!m_hwnd || picked == Picked::Cancelled) {
        // The window closed while the picker was open, or the user cancelled.
        return;
    }
    if (picked != Picked::File) {
        ShowShuangpinError(L"無法匯入雙拼方案", picked == Picked::NoDialog ? L"無法開啟檔案選擇視窗。" : L"無法讀取這個檔案。");
        return;
    }
    char* nameRaw = nullptr;
    char* errRaw = nullptr;
    const int32_t ok = sj_settings_import_shuangpin_file(reinterpret_cast<const uint16_t*>(path.p), &nameRaw, &errRaw);
    FfiString name(nameRaw);
    FfiString errMsg(errRaw);
    if (!ok) {
        ShowShuangpinError(L"無法匯入雙拼方案", errMsg.ptr ? json::Utf8ToHstring(errMsg.View()) : winrt::hstring(L"無法匯入這個檔案。"));
        return;
    }
    auto& s = m_state.settings;
    s.shuangpin_scheme = 2;
    s.shuangpin_custom_installed = true;
    m_shuangpinResetIncomplete = false;
    const std::string clean(name.View());
    if (clean.empty()) {
        s.shuangpin_custom_name.reset();
    } else {
        s.shuangpin_custom_name = clean;
    }
    RepopulateShuangpinCombo();
    UpdateDynamicControls();
}

winrt::fire_and_forget MainWindow::ShowShuangpinError(winrt::hstring title, winrt::hstring message) {
    if (m_dialogOpen || !m_rootGrid.XamlRoot()) {
        co_return;
    }
    m_dialogOpen = true;
    auto weak = weak_from_this();

    muxc::ContentDialog dlg;
    dlg.XamlRoot(m_rootGrid.XamlRoot());
    dlg.Language(L"zh-TW");
    dlg.FontFamily(FontText());
    dlg.Title(winrt::box_value(title));
    {
        muxc::TextBlock body;
        body.Text(message);
        body.FontFamily(FontText());
        body.TextWrapping(mux::TextWrapping::Wrap);
        dlg.Content(body);
    }
    dlg.CloseButtonText(L"確定");
    dlg.DefaultButton(muxc::ContentDialogButton::Close);
    try {
        co_await dlg.ShowAsync();
    } catch (...) {
    }
    if (auto self = weak.lock()) {
        self->m_dialogOpen = false;
    }
}

winrt::fire_and_forget MainWindow::RunClearLearningFlow() {
    if (m_dialogOpen || !m_rootGrid.XamlRoot()) {
        co_return;
    }
    m_dialogOpen = true;
    auto weak = weak_from_this();

    muxc::ContentDialog confirm;
    confirm.XamlRoot(m_rootGrid.XamlRoot());
    confirm.Language(L"zh-TW");
    confirm.FontFamily(FontText());
    confirm.Title(winrt::box_value(L"清除選字記憶？"));
    {
        muxc::TextBlock body;
        body.Text(json::Utf8ToHstring(sj_settings_clear_learning_question()));
        body.FontFamily(FontText());
        body.TextWrapping(mux::TextWrapping::Wrap);
        confirm.Content(body);
    }
    confirm.PrimaryButtonText(L"清除");
    confirm.CloseButtonText(L"取消");
    confirm.DefaultButton(muxc::ContentDialogButton::Close);

    auto res = muxc::ContentDialogResult::None;
    try {
        res = co_await confirm.ShowAsync();
    } catch (...) {
        if (auto self = weak.lock()) {
            self->m_dialogOpen = false;
        }
        co_return;
    }

    auto self = weak.lock();
    if (!self) {
        co_return;
    }

    if (res == muxc::ContentDialogResult::Primary) {
        const int32_t cleared = sj_settings_clear_learning();
        muxc::ContentDialog feedback;
        feedback.XamlRoot(self->m_rootGrid.XamlRoot());
        feedback.Language(L"zh-TW");
        feedback.FontFamily(FontText());
        if (cleared) {
            feedback.Title(winrt::box_value(L"已清除選字記憶"));
            feedback.Content(winrt::box_value(L"本機選字記憶已清除完成。"));
        } else {
            feedback.Title(winrt::box_value(L"無法清除選字記憶"));
            feedback.Content(winrt::box_value(
                L"選字記憶清除失敗。可能有其他登入工作階段正在使用，或本機檔案無法存取。"));
        }
        feedback.CloseButtonText(L"確定");
        feedback.DefaultButton(muxc::ContentDialogButton::Close);
        try {
            co_await feedback.ShowAsync();
        } catch (...) {
        }
        if (auto stillAlive = weak.lock()) {
            stillAlive->m_dialogOpen = false;
            stillAlive->RefreshExternal();
        }
        co_return;
    }

    self->m_dialogOpen = false;
}

mux::UIElement MainWindow::BuildPage4Diagnostics() {
    auto& s = m_state.settings;

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"診斷"));

    root.Children().Append(MakeBoolToggleCard(
        L"記錄偶發問題的診斷資料",
        L"只存在這台電腦的記憶體裡，不會自動送出，也不記你打的字。切換開關或結束常駐程序時會立刻清空。",
        601,
        s.diag_log,
        "DiagLog",
        &m_ctrls.diagLogToggle,
        [this](bool) {
            m_state.host.diag_empty = true;
        }));

    {
        muxc::Button copyBtn;
        muxa::AutomationProperties::SetAutomationId(copyBtn, L"602");
        copyBtn.Content(winrt::box_value(L"複製診斷紀錄…"));
        copyBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        copyBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->RunDiagPreviewFlow();
            }
        });
        m_ctrls.diagCopyBtn = copyBtn;

        root.Children().Append(MakeSettingCard(
            L"診斷紀錄預覽與複製",
            L"複製時將略過 Windows 剪貼簿歷程與雲端同步",
            copyBtn));
    }

    {
        muxc::TextBlock fb;
        fb.FontFamily(FontText());
        fb.FontSize(12.0);
        fb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { fb.Foreground(br); }
        fb.Visibility(mux::Visibility::Collapsed);
        fb.Margin({4.0, 4.0, 4.0, 0.0});
        m_themedSubtitles.push_back(fb);
        m_ctrls.diagFeedback = fb;
        root.Children().Append(fb);
    }

    return root;
}

winrt::fire_and_forget MainWindow::RunDiagPreviewFlow() {
    if (m_dialogOpen || !m_rootGrid.XamlRoot()) {
        co_return;
    }
    const DiagPreviewData preview = FetchDiagPreview();
    if (!preview.ok || preview.empty) {
        if (m_ctrls.diagFeedback) {
            m_ctrls.diagFeedback.Text(L"目前沒有可複製的診斷紀錄。");
            m_ctrls.diagFeedback.Visibility(mux::Visibility::Visible);
        }
        RefreshExternal();
        co_return;
    }

    m_dialogOpen = true;
    auto weak = weak_from_this();

    muxc::ContentDialog dlg;
    dlg.XamlRoot(m_rootGrid.XamlRoot());
    dlg.Language(L"zh-TW");
    dlg.FontFamily(FontText());
    dlg.Title(winrt::box_value(L"診斷紀錄預覽"));
    dlg.PrimaryButtonText(L"複製");
    dlg.CloseButtonText(L"取消");
    dlg.DefaultButton(muxc::ContentDialogButton::Primary);

    muxc::TextBlock previewTb;
    previewTb.Text(json::Utf8ToHstring(preview.text));
    previewTb.IsTextSelectionEnabled(false);
    previewTb.FontFamily(FontMono());
    previewTb.FontSize(12.0);
    previewTb.TextWrapping(mux::TextWrapping::Wrap);

    muxc::ScrollViewer scroller;
    scroller.VerticalScrollBarVisibility(muxc::ScrollBarVisibility::Auto);
    scroller.HorizontalScrollBarVisibility(muxc::ScrollBarVisibility::Disabled);
    scroller.MaxHeight(340.0);
    scroller.Content(previewTb);

    muxc::Border box;
    box.MinWidth(460.0);
    if (auto br = ThemeBrush(L"CardStrokeColorDefaultBrush")) { box.BorderBrush(br); }
    box.BorderThickness({1.0, 1.0, 1.0, 1.0});
    box.CornerRadius({4.0, 4.0, 4.0, 4.0});
    box.Padding({10.0, 8.0, 10.0, 8.0});
    box.Child(scroller);
    dlg.Content(box);

    auto res = muxc::ContentDialogResult::None;
    try {
        res = co_await dlg.ShowAsync();
    } catch (...) {
        if (auto self = weak.lock()) {
            self->m_dialogOpen = false;
        }
        co_return;
    }

    auto self = weak.lock();
    if (!self) {
        co_return;
    }
    self->m_dialogOpen = false;

    if (res == muxc::ContentDialogResult::Primary) {
        const int32_t rc = sj_settings_copy_diag_checked(
            reinterpret_cast<intptr_t>(self->m_hwnd),
            preview.clear_gen,
            preview.text.c_str());
        if (self->m_ctrls.diagFeedback) {
            if (rc == 1) {
                self->m_ctrls.diagFeedback.Text(L"已複製診斷紀錄到剪貼簿（已套用隱私保護標記）。");
            } else if (rc == 0) {
                self->m_ctrls.diagFeedback.Text(L"診斷紀錄在複製前已變動或清空，已取消複製。");
            } else {
                self->m_ctrls.diagFeedback.Text(L"複製診斷紀錄到剪貼簿失敗。");
            }
            self->m_ctrls.diagFeedback.Visibility(mux::Visibility::Visible);
        }
    }
    self->RefreshExternal();
}

mux::UIElement MainWindow::BuildPage5About() {
    auto& u = m_state.update;

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"關於"));

    // Product card
    {
        muxc::Button siteBtn;
        muxa::AutomationProperties::SetAutomationId(siteBtn, L"701");
        siteBtn.Content(winrt::box_value(L"開啟網站（bopomola.dev）"));
        siteBtn.FontFamily(FontText());
        std::weak_ptr<MainWindow> weak = weak_from_this();
        siteBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                sj_settings_open_website(reinterpret_cast<intptr_t>(self->m_hwnd));
            }
        });

        std::wstring verSub = L"版本：" + json::Utf8ToWide(sj_settings_app_version());
        root.Children().Append(MakeSettingCard(
            json::Utf8ToWide(sj_settings_product_name()),
            verSub,
            siteBtn));
    }

    // Section: 更新
    root.Children().Append(MakeSectionHeader(L"更新"));
    {
        auto autoChk = MakeToggle(702, L"自動檢查更新", u.auto_check, [&u](bool on) -> bool {
            if (!sj_settings_write_update_flag(0, on ? 1 : 0)) {
                return false;
            }
            u.auto_check = on;
            return true;
        });
        m_ctrls.autoCheckToggle = autoChk;
        muxc::StackPanel rp;
        rp.Orientation(muxc::Orientation::Horizontal);
        rp.Spacing(12.0);
        rp.Children().Append(autoChk.stateLabel);
        rp.Children().Append(autoChk.toggle);
        root.Children().Append(MakeSettingCard(
            L"自動檢查更新",
            L"依下方檢查頻率在背景檢查是否有新版本",
            rp));
    }
    {
        auto intervalCombo = MakeCheckedCombo(
            707,
            L"檢查頻率",
            {L"每小時", L"每 6 小時", L"每天", L"每 3 天", L"每週", L"每月"},
            UpdateIntervalIndex(u.check_interval_secs),
            [&u](int idx) -> std::optional<int> {
                const size_t clamped = static_cast<size_t>(std::clamp(idx, 0, static_cast<int>(kUpdateIntervalPresets.size()) - 1));
                const uint32_t secs = kUpdateIntervalPresets[clamped];
                if (!sj_settings_write_update_check_interval(secs)) {
                    return UpdateIntervalIndex(u.check_interval_secs);
                }
                u.check_interval_secs = secs;
                return std::nullopt;
            });
        m_ctrls.intervalCombo = intervalCombo;
        root.Children().Append(MakeSettingCard(
            L"檢查頻率",
            L"設定自動檢查更新的間隔（預設每天）",
            intervalCombo));
    }
    {
        auto notifyChk = MakeToggle(703, L"有新版本時顯示系統通知", u.notify, [&u](bool on) -> bool {
            if (!sj_settings_write_update_flag(1, on ? 1 : 0)) {
                return false;
            }
            u.notify = on;
            return true;
        });
        m_ctrls.notifyToggle = notifyChk;
        muxc::StackPanel rp;
        rp.Orientation(muxc::Orientation::Horizontal);
        rp.Spacing(12.0);
        rp.Children().Append(notifyChk.stateLabel);
        rp.Children().Append(notifyChk.toggle);
        root.Children().Append(MakeSettingCard(
            L"有新版本時顯示系統通知",
            L"發現新版本時透過系統通知提醒",
            rp));
    }

    // Update action card
    {
        muxc::StackPanel cardStack;
        cardStack.Spacing(10.0);

        muxc::TextBlock statusTb;
        muxa::AutomationProperties::SetAutomationId(statusTb, L"704");
        statusTb.Text(FormatUpdateStatusText(u, m_checkingUpdate));
        statusTb.FontFamily(FontText());
        statusTb.FontSize(13.0);
        statusTb.TextWrapping(mux::TextWrapping::Wrap);
        m_ctrls.updateStatus = statusTb;
        cardStack.Children().Append(statusTb);

        muxc::StackPanel btnRow;
        btnRow.Orientation(muxc::Orientation::Horizontal);
        btnRow.Spacing(8.0);

        std::weak_ptr<MainWindow> weak = weak_from_this();

        muxc::Button checkBtn;
        muxa::AutomationProperties::SetAutomationId(checkBtn, L"705");
        checkBtn.Content(winrt::box_value(L"立即檢查更新"));
        checkBtn.FontFamily(FontText());
        checkBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->StartUpdateCheck();
            }
        });
        m_ctrls.checkNowBtn = checkBtn;

        muxc::Button updateBtn;
        muxa::AutomationProperties::SetAutomationId(updateBtn, L"706");
        updateBtn.Content(winrt::box_value(L"立即更新"));
        updateBtn.FontFamily(FontText());
        TryApplyAccentButtonStyle(updateBtn);
        updateBtn.Visibility(mux::Visibility::Collapsed);
        updateBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->StartInAppUpdate();
            }
        });
        m_ctrls.downloadBtn = updateBtn;

        muxc::Button cancelBtn;
        muxa::AutomationProperties::SetAutomationId(cancelBtn, L"709");
        cancelBtn.Content(winrt::box_value(L"取消"));
        cancelBtn.FontFamily(FontText());
        cancelBtn.Visibility(mux::Visibility::Collapsed);
        cancelBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->CancelInAppUpdate();
            }
        });
        m_ctrls.updateCancelBtn = cancelBtn;

        btnRow.Children().Append(checkBtn);
        btnRow.Children().Append(updateBtn);
        btnRow.Children().Append(cancelBtn);
        cardStack.Children().Append(btnRow);

        muxc::ProgressBar progress;
        muxa::AutomationProperties::SetAutomationId(progress, L"708");
        muxa::AutomationProperties::SetName(progress, L"更新下載進度");
        progress.Minimum(0.0);
        progress.Maximum(100.0);
        progress.IsIndeterminate(true);
        progress.Visibility(mux::Visibility::Collapsed);
        m_ctrls.updateProgress = progress;
        cardStack.Children().Append(progress);

        muxc::TextBlock noteTb;
        muxa::AutomationProperties::SetAutomationId(noteTb, L"711");
        noteTb.FontFamily(FontText());
        noteTb.FontSize(12.0);
        noteTb.TextWrapping(mux::TextWrapping::Wrap);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { noteTb.Foreground(br); }
        m_themedSubtitles.push_back(noteTb);
        noteTb.Visibility(mux::Visibility::Collapsed);
        m_ctrls.updateInAppNote = noteTb;
        cardStack.Children().Append(noteTb);

        muxc::HyperlinkButton fallbackLink;
        muxa::AutomationProperties::SetAutomationId(fallbackLink, L"710");
        fallbackLink.Content(winrt::box_value(L"改用瀏覽器下載"));
        fallbackLink.FontFamily(FontText());
        fallbackLink.Padding({0.0, 2.0, 0.0, 2.0});
        fallbackLink.Visibility(mux::Visibility::Collapsed);
        fallbackLink.Click([weak](auto&&, auto&&) {
            auto self = weak.lock();
            if (!self) {
                return;
            }
            auto const& upd = self->m_state.update;
            if (upd.has_available_version) {
                sj_settings_open_download_page(
                    reinterpret_cast<intptr_t>(self->m_hwnd),
                    upd.avail_major,
                    upd.avail_minor,
                    upd.avail_patch);
            } else if (self->m_inAppUpdate.has_version) {
                sj_settings_open_download_page(
                    reinterpret_cast<intptr_t>(self->m_hwnd),
                    self->m_inAppUpdate.ver_major,
                    self->m_inAppUpdate.ver_minor,
                    self->m_inAppUpdate.ver_patch);
            } else {
                sj_settings_open_website(reinterpret_cast<intptr_t>(self->m_hwnd));
            }
        });
        m_ctrls.updateFallbackLink = fallbackLink;
        cardStack.Children().Append(fallbackLink);

        root.Children().Append(MakeCard(cardStack));
    }

    // Section: 語言模型（預設收合，展開檢視細項）
    {
        muxc::StackPanel modelsStack;
        modelsStack.Spacing(4.0);
        if (m_state.models.empty()) {
            muxc::TextBlock emptyTb;
            emptyTb.Text(L"未找到已安裝的語言模型資訊。");
            emptyTb.FontFamily(FontText());
            emptyTb.FontSize(12.0);
            if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { emptyTb.Foreground(br); }
            m_themedSubtitles.push_back(emptyTb);
            modelsStack.Children().Append(emptyTb);
        } else {
            for (auto const& m : m_state.models) {
                std::wstring line =
                    json::Utf8ToWide(m.code) + L"  ·  " +
                    json::Utf8ToWide(m.role) + L"  ·  " +
                    json::Utf8ToWide(m.file) + L" (" +
                    json::Utf8ToWide(m.sha256_short) + L")";
                muxc::TextBlock rowTb;
                rowTb.Text(line);
                rowTb.FontFamily(FontText());
                rowTb.FontSize(12.0);
                rowTb.TextWrapping(mux::TextWrapping::Wrap);
                modelsStack.Children().Append(rowTb);
            }
        }
        muxc::Expander modelsExpander;
        modelsExpander.Header(winrt::box_value(L"語言模型資訊"));
        modelsExpander.FontFamily(FontText());
        modelsExpander.HorizontalAlignment(mux::HorizontalAlignment::Stretch);
        modelsExpander.HorizontalContentAlignment(mux::HorizontalAlignment::Stretch);
        modelsExpander.Margin({0.0, 12.0, 0.0, 0.0});
        modelsExpander.IsExpanded(false);
        modelsExpander.Content(modelsStack);
        root.Children().Append(modelsExpander);
    }

    // Bottom informational note: 開放原始碼授權
    {
        muxc::TextBlock licNote;
        licNote.Text(L"開放原始碼授權：程式以 Apache-2.0 授權釋出；詞庫與模型的授權與出處位於安裝資料夾的 LICENSES。");
        licNote.FontFamily(FontText());
        licNote.FontSize(12.0);
        licNote.TextWrapping(mux::TextWrapping::Wrap);
        licNote.Margin({4.0, 10.0, 4.0, 0.0});
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { licNote.Foreground(br); }
        m_themedSubtitles.push_back(licNote);
        root.Children().Append(licNote);
    }

    return root;
}

// docs/spec/user-words.md §6.
mux::UIElement MainWindow::BuildPage6UserWords() {
    std::weak_ptr<MainWindow> weak = weak_from_this();

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"自訂詞"));

    // What the user should know or do: UpdateUserWordsNotices.
    muxc::StackPanel notices;
    notices.Spacing(6.0);
    notices.Visibility(mux::Visibility::Collapsed);
    m_ctrls.uwNotices = notices;
    root.Children().Append(notices);

    // A word that is typed in, and a file of them.
    {
        auto box = [weak](wchar_t const* id, wchar_t const* name, wchar_t const* hint) {
            muxc::TextBox tb;
            muxa::AutomationProperties::SetAutomationId(tb, id);
            muxa::AutomationProperties::SetName(tb, name);
            tb.PlaceholderText(hint);
            tb.FontFamily(FontText());
            tb.VerticalAlignment(mux::VerticalAlignment::Center);
            tb.KeyDown([weak](auto&&, mux::Input::KeyRoutedEventArgs const& e) {
                auto self = weak.lock();
                if (self && e.Key() == winrt::Windows::System::VirtualKey::Enter && !e.KeyStatus().WasKeyDown) {
                    e.Handled(true);
                    self->AddUserWord();
                }
            });
            return tb;
        };
        m_ctrls.uwWord = box(L"353", L"詞", L"詞");
        m_ctrls.uwReading = box(L"354", L"注音", L"注音，音節之間空一格");
        TakeReadingKeys(m_ctrls.uwReading);
        auto see = [weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->SeeReadingFill();
            }
        };
        m_ctrls.uwWord.TextChanged(see);
        m_ctrls.uwReading.TextChanged(see);
        auto composing = [weak](bool on) {
            auto self = weak.lock();
            if (self && self->m_ctrls.uwComposing != on) {
                self->m_ctrls.uwComposing = on;
                self->SeeReadingFill();
            }
        };
        m_ctrls.uwWord.TextCompositionStarted([composing](auto&&, auto&&) { composing(true); });
        m_ctrls.uwWord.TextCompositionEnded([composing](auto&&, auto&&) { composing(false); });
        m_ctrls.uwWord.LostFocus([composing](auto&&, auto&&) { composing(false); }); // whatever the input method has said

        muxc::Button addBtn;
        muxa::AutomationProperties::SetAutomationId(addBtn, L"355");
        addBtn.Content(winrt::box_value(L"加入"));
        addBtn.FontFamily(FontText());
        addBtn.IsEnabled(false);
        addBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->AddUserWord();
            }
        });
        m_ctrls.uwAddBtn = addBtn;

        muxc::Button importBtn;
        muxa::AutomationProperties::SetAutomationId(importBtn, L"356");
        importBtn.Content(winrt::box_value(L"匯入…"));
        importBtn.FontFamily(FontText());
        importBtn.IsEnabled(false);
        importBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->PickUserWordsFile();
            }
        });
        m_ctrls.uwImportBtn = importBtn;

        muxc::TextBlock more;
        more.Text(
            L"打好詞之後，會自動帶出注音。字有別的讀音時，直接改注音就好，改過就不會再自動換掉。\n\n"
            L"鍵盤排列是標準或倚天時，在注音欄直接按注音鍵就能打，不用切換輸入法。標了聲調再打下一個字，中間會自動空格；一聲請按空白鍵。");
        more.FontFamily(FontText());
        more.TextWrapping(mux::TextWrapping::Wrap);
        more.MaxWidth(320.0);
        muxc::Flyout flyout;
        flyout.Content(more);
        muxc::FontIcon icon;
        icon.Glyph(L"\uE946");
        icon.FontSize(14.0);
        muxc::Button infoBtn;
        muxa::AutomationProperties::SetAutomationId(infoBtn, L"371");
        muxa::AutomationProperties::SetName(infoBtn, L"加入自訂詞的說明");
        infoBtn.Content(icon);
        infoBtn.Flyout(flyout);

        muxc::Grid line;
        line.ColumnSpacing(8.0);
        const mux::GridLength widths[] = {
            {2.0, mux::GridUnitType::Star},
            {3.0, mux::GridUnitType::Star},
            {1.0, mux::GridUnitType::Auto},
            {1.0, mux::GridUnitType::Auto},
            {1.0, mux::GridUnitType::Auto}};
        const mux::FrameworkElement parts[] = {m_ctrls.uwWord, m_ctrls.uwReading, addBtn, importBtn, infoBtn};
        for (int i = 0; i < 5; ++i) {
            muxc::ColumnDefinition column;
            column.Width(widths[i]);
            line.ColumnDefinitions().Append(column);
            muxc::Grid::SetColumn(parts[i], i);
            line.Children().Append(parts[i]);
        }
        m_ctrls.uwEntryCard = MakeCard(line);
        root.Children().Append(m_ctrls.uwEntryCard);
    }

    // What came of the last change (directly below entry row so format/add errors appear next to the inputs).
    {
        muxc::TextBlock message;
        muxa::AutomationProperties::SetAutomationId(message, L"345");
        muxa::AutomationProperties::SetLiveSetting(message, muxap::AutomationLiveSetting::Polite);
        message.FontFamily(FontText());
        message.FontSize(13.0);
        message.TextWrapping(mux::TextWrapping::Wrap);
        message.Margin({4.0, 2.0, 4.0, 2.0});
        message.Visibility(mux::Visibility::Collapsed);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { message.Foreground(br); }
        m_ctrls.uwMessage = message;
        root.Children().Append(message);
    }

    muxc::TextBox search;
    muxa::AutomationProperties::SetAutomationId(search, L"342");
    muxa::AutomationProperties::SetName(search, L"搜尋詞或注音");
    search.PlaceholderText(L"搜尋詞或注音");
    search.FontFamily(FontText());
    search.TextChanged([weak](winrt::Windows::Foundation::IInspectable const& sender, auto&&) {
        auto self = weak.lock();
        if (!self) {
            return;
        }
        const winrt::hstring text = sender.as<muxc::TextBox>().Text();
        sj_user_words_search(self->m_userWords.get(), reinterpret_cast<uint16_t const*>(text.c_str()), text.size());
        self->UpdateUserWords();
    });
    m_ctrls.uwSearch = search;
    root.Children().Append(search);

    {
        muxc::ListView list;
        muxa::AutomationProperties::SetAutomationId(list, L"343");
        muxa::AutomationProperties::SetName(list, L"自訂詞");
        list.SelectionMode(muxc::ListViewSelectionMode::None);
        list.ItemTemplate(mux::Markup::XamlReader::Load(kUserWordsRowTemplate).as<mux::DataTemplate>());
        list.ContainerContentChanging([weak](auto&&, muxc::ContainerContentChangingEventArgs const& args) {
            if (auto self = weak.lock()) {
                self->FillUserWordsRow(args);
            }
        });
        m_ctrls.uwItems = winrt::single_threaded_observable_vector<winrt::Windows::Foundation::IInspectable>();
        list.ItemsSource(m_ctrls.uwItems);
        m_ctrls.uwList = list;

        muxc::TextBlock placeholder;
        muxa::AutomationProperties::SetAutomationId(placeholder, L"344");
        muxa::AutomationProperties::SetLiveSetting(placeholder, muxap::AutomationLiveSetting::Polite);
        placeholder.FontFamily(FontText());
        placeholder.FontSize(14.0);
        placeholder.TextWrapping(mux::TextWrapping::Wrap);
        placeholder.TextAlignment(mux::TextAlignment::Center);
        placeholder.Margin({16.0, 0.0, 16.0, 0.0});
        placeholder.HorizontalAlignment(mux::HorizontalAlignment::Center);
        placeholder.VerticalAlignment(mux::VerticalAlignment::Center);
        placeholder.Visibility(mux::Visibility::Collapsed);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { placeholder.Foreground(br); }
        m_themedSubtitles.push_back(placeholder);
        m_ctrls.uwPlaceholder = placeholder;

        muxc::Grid panel;
        panel.Height(kUserWordsListHeight);
        panel.Children().Append(list);
        panel.Children().Append(placeholder);
        m_ctrls.uwListCard = MakeCard(panel, {0.0, 0.0, 0.0, 0.0});
        root.Children().Append(m_ctrls.uwListCard);
    }

    // The page is left as soon as what it waits for has worked.
    {
        muxc::ProgressBar leaving;
        muxa::AutomationProperties::SetAutomationId(leaving, L"351");
        muxa::AutomationProperties::SetName(leaving, L"處理中");
        leaving.IsIndeterminate(true);
        leaving.Margin({4.0, 4.0, 4.0, 0.0});
        leaving.Visibility(mux::Visibility::Collapsed);
        m_ctrls.uwLeaving = leaving;
        root.Children().Append(leaving);
    }

    {
        muxc::TextBlock more;
        more.Text(L"移除一個詞，也會忘掉選字記憶裡學到的這個詞。選字記憶還記著你改選的字前面一兩個字，那裡可能留著它；要全部清掉，請再清除選字記憶。");
        more.FontFamily(FontText());
        more.TextWrapping(mux::TextWrapping::Wrap);
        more.MaxWidth(320.0);
        muxc::Flyout flyout;
        flyout.Content(more);

        muxc::FontIcon icon;
        icon.Glyph(L"\uE946");
        icon.FontSize(14.0);
        muxc::Button infoBtn;
        muxa::AutomationProperties::SetAutomationId(infoBtn, L"346");
        muxa::AutomationProperties::SetName(infoBtn, L"移除與清除自訂詞的說明");
        infoBtn.Content(icon);
        infoBtn.Flyout(flyout);

        muxc::Button clearBtn;
        muxa::AutomationProperties::SetAutomationId(clearBtn, L"347");
        clearBtn.Content(winrt::box_value(L"清除自訂詞…"));
        clearBtn.FontFamily(FontText());
        clearBtn.IsEnabled(false);
        clearBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                sj_user_words_clear(self->m_userWords.get());
                self->ConfirmUserWords();
            }
        });
        m_ctrls.uwClearBtn = clearBtn;

        muxc::StackPanel line;
        line.Orientation(muxc::Orientation::Horizontal);
        line.Spacing(8.0);
        line.Margin({0.0, 8.0, 0.0, 0.0});
        line.Children().Append(clearBtn);
        line.Children().Append(infoBtn);
        root.Children().Append(line);
    }

    return root;
}

// The page 選字記憶 or 自訂詞 is there, or came to the front again.
void MainWindow::RefreshUserWords() {
    if (m_activePage == kMemoryPage) {
        sj_user_words_count(m_userWords.get());
    } else if (m_activePage == kUserWordsPage) {
        sj_user_words_foreground(m_userWords.get());
    } else {
        return;
    }
    UpdateUserWords();
}

// After every call that may have changed m_userWords: starts what is to be asked for, and makes the controls show what there is.
void MainWindow::UpdateUserWords() {
    SjUserWords* words = m_userWords.get();
    if (!words) {
        return;
    }
    StartUserWordsJob();
    UpdateUserWordsImport();
    if (m_activePage == kMemoryPage) {
        if (m_ctrls.userWordsSummary) {
            m_ctrls.userWordsSummary.Text(UserWordsText(words, SJ_USER_WORDS_TEXT_SUMMARY).value_or(winrt::hstring{}));
        }
        return;
    }
    if (m_activePage != kUserWordsPage || !m_ctrls.uwList) {
        return;
    }

    const uint32_t state = sj_user_words_state(words);
    if (!(state & SJ_USER_WORDS_OPEN)) {
        // What the user waited for has worked, and the page is left.
        const int to = m_leaveUserWordsTo.value_or(kMemoryPage);
        const bool runInAppUpdate = m_pendingInAppUpdate && to == kAboutPage;
        m_leaveUserWordsTo.reset();
        m_pendingInAppUpdate = false;
        if (to == kCloseWindow) {
            m_window.Close();
            return;
        }
        {
            SyncGuard guard(m_syncing);
            m_navView.SelectedItem(m_navItems[static_cast<size_t>(to)]);
        }
        SelectPage(to);
        if (runInAppUpdate && !m_updatingInApp) {
            StartInAppUpdate();
        }
        return;
    }
    if (state & SJ_USER_WORDS_CAN_CHANGE) {
        m_leaveUserWordsTo.reset(); // nothing is waited for any more, so something did not work: the page says what
        m_pendingInAppUpdate = false;
    }

    UpdateUserWordsNotices();
    const auto shown = (state & SJ_USER_WORDS_LIST) ? mux::Visibility::Visible : mux::Visibility::Collapsed;
    m_ctrls.uwSearch.Visibility(shown);
    m_ctrls.uwListCard.Visibility(shown);
    m_ctrls.uwEntryCard.Visibility(shown);
    m_ctrls.uwAddBtn.IsEnabled((state & SJ_USER_WORDS_CAN_ADD) != 0);
    m_ctrls.uwImportBtn.IsEnabled((state & SJ_USER_WORDS_CAN_ADD) != 0);
    if (sj_user_words_take_added(words)) {
        // The boxes stayed open while the answer was awaited: what was typed into them since is the next word, and stays.
        const bool wordSent = m_ctrls.uwWord.Text() == m_ctrls.uwSentWord;
        const bool readingSent = m_ctrls.uwReading.Text() == m_ctrls.uwSentReading;
        const bool there = m_ctrls.uwReading.FocusState() != mux::FocusState::Unfocused;
        if (wordSent) {
            m_ctrls.uwWord.Text(L"");
        }
        if (readingSent) {
            m_ctrls.uwReading.Text(L"");
            sj_reading_fill_clear(m_readingFill.get()); // whatever is in 詞 now is another word, also when its reading was typed over
        }
        if (wordSent && readingSent && there) {
            m_ctrls.uwWord.Focus(mux::FocusState::Programmatic);
        }
        m_ctrls.uwSentWord = {};
        m_ctrls.uwSentReading = {};
        SeeReadingFill();
    }
    SayText(m_ctrls.uwPlaceholder, UserWordsText(words, SJ_USER_WORDS_TEXT_PLACEHOLDER).value_or(winrt::hstring{}));
    m_ctrls.uwMessageIsError = (state & SJ_USER_WORDS_MESSAGE_ERROR) != 0;
    if (auto br = ThemeBrush(m_ctrls.uwMessageIsError ? L"SystemFillColorCriticalBrush" : L"TextFillColorSecondaryBrush")) {
        m_ctrls.uwMessage.Foreground(br);
    }
    SayText(m_ctrls.uwMessage, UserWordsText(words, SJ_USER_WORDS_TEXT_MESSAGE).value_or(winrt::hstring{}));
    for (auto const& button : m_ctrls.uwNoticeButtons) {
        button.IsEnabled((state & SJ_USER_WORDS_CAN_CHANGE) != 0);
    }
    m_ctrls.uwClearBtn.IsEnabled((state & SJ_USER_WORDS_CAN_CLEAR) != 0);
    m_ctrls.uwLeaving.Visibility((state & SJ_USER_WORDS_LEAVING) ? mux::Visibility::Visible : mux::Visibility::Collapsed);
    UpdateUserWordsRows();
}

void MainWindow::UpdateUserWordsNotices() {
    SjUserWords* words = m_userWords.get();
    std::vector<std::pair<winrt::hstring, uint32_t>> notices;
    for (uint32_t i = 0;; ++i) {
        auto text = UserWordsText(words, SJ_USER_WORDS_TEXT_NOTICE, i);
        if (!text) {
            break;
        }
        notices.emplace_back(*text, sj_user_words_notice_button(words, i));
    }
    if (notices == m_ctrls.uwNoticesShown) {
        return;
    }

    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto panel = m_ctrls.uwNotices.Children();
    panel.Clear();
    m_ctrls.uwNoticeButtons.clear();
    for (uint32_t i = 0; i < notices.size(); ++i) {
        const uint32_t press = notices[i].second;
        muxc::InfoBar bar;
        bar.Severity(muxc::InfoBarSeverity::Warning);
        bar.IsClosable(false);
        bar.FontFamily(FontText());
        bar.Message(notices[i].first);
        if (press != 0) {
            muxc::Button button;
            muxa::AutomationProperties::SetAutomationId(button, winrt::to_hstring(348u + i));
            button.Content(winrt::box_value(UserWordsText(words, SJ_USER_WORDS_TEXT_NOTICE_BUTTON, i).value_or(winrt::hstring{})));
            button.FontFamily(FontText());
            button.Click([weak, press](auto&&, auto&&) {
                if (auto self = weak.lock()) {
                    sj_user_words_press(self->m_userWords.get(), press);
                    self->UpdateUserWords();
                    self->ConfirmUserWords();
                }
            });
            bar.ActionButton(button);
            m_ctrls.uwNoticeButtons.push_back(button);
        }
        bar.IsOpen(true);
        panel.Append(bar);
    }
    m_ctrls.uwNotices.Visibility(notices.empty() ? mux::Visibility::Collapsed : mux::Visibility::Visible);
    m_ctrls.uwNoticesShown = std::move(notices);
}

void MainWindow::UpdateUserWordsRows() {
    using winrt::Windows::Foundation::IInspectable;
    SjUserWords* words = m_userWords.get();
    // Asked before the row goes. An answer can take seconds: whoever has gone on to another button would press the one the keyboard is taken to.
    const bool waits = m_ctrls.uwPressed && m_ctrls.uwPressed.FocusState() != mux::FocusState::Unfocused;
    uint32_t count = 0;
    const SjUserWordsEdit* edits = sj_user_words_edits(words, &count);
    if (count != 0 && edits[0].what == SJ_USER_WORDS_EDIT_CLEAR) {
        std::vector<IInspectable> items;
        items.reserve(count - 1);
        for (uint32_t i = 1; i < count; ++i) {
            items.push_back(winrt::box_value(edits[i].row));
        }
        m_ctrls.uwItems = winrt::single_threaded_observable_vector<IInspectable>(std::move(items));
        m_ctrls.uwList.ItemsSource(m_ctrls.uwItems);
    } else {
        // The rows that stay are not touched: the list keeps its place, and a button that is held down goes on belonging to its word.
        for (uint32_t i = 0; i < count; ++i) {
            if (edits[i].what == SJ_USER_WORDS_EDIT_REMOVE) {
                m_ctrls.uwItems.RemoveAt(edits[i].at);
            } else {
                m_ctrls.uwItems.InsertAt(edits[i].at, winrt::box_value(edits[i].row));
            }
        }
    }
    for (auto const& [number, shown] : m_ctrls.uwRows) {
        shown.remove.IsEnabled((sj_user_words_row(words, number) & SJ_USER_WORDS_ROW_CAN_REMOVE) != 0);
    }

    uint64_t row = 0;
    const uint32_t focus = sj_user_words_take_focus(words, &row);
    if (focus == 0) {
        return;
    }
    m_ctrls.uwPressed = nullptr;
    if (!waits) {
        return;
    }
    if (focus == 1) {
        FocusUserWordsRow(row);
    } else {
        m_ctrls.uwSearch.Focus(mux::FocusState::Programmatic);
    }
}

// The list gives a container to a row, or takes it back for another one. Every row gets a button of its own that never belongs to another word: a press that
// began before the list changed ends on that button or nowhere.
void MainWindow::FillUserWordsRow(muxc::ContainerContentChangingEventArgs const& args) {
    auto container = args.ItemContainer();
    auto grid = container.ContentTemplateRoot().try_as<muxc::Grid>();
    if (!grid) {
        return;
    }
    args.Handled(true);
    auto word = grid.Children().GetAt(0).as<muxc::TextBlock>();
    auto reading = grid.Children().GetAt(1).as<muxc::TextBlock>();
    auto place = grid.Children().GetAt(2).as<muxc::Border>();

    if (auto old = grid.Tag()) {
        auto it = m_ctrls.uwRows.find(winrt::unbox_value<uint64_t>(old));
        if (it != m_ctrls.uwRows.end() && it->second.container == container) {
            m_ctrls.uwRows.erase(it);
        }
    }
    grid.Tag(nullptr);
    place.Child(nullptr);
    word.Text(L"");
    reading.Text(L"");
    muxa::AutomationProperties::SetName(container, L"");
    if (args.InRecycleQueue() || !args.Item()) {
        return;
    }

    SjUserWords* words = m_userWords.get();
    const uint64_t row = winrt::unbox_value<uint64_t>(args.Item());
    const auto wordText = UserWordsText(words, SJ_USER_WORDS_TEXT_WORD, row);
    const auto readingText = UserWordsText(words, SJ_USER_WORDS_TEXT_READING, row);
    if (!wordText || !readingText) {
        return;
    }
    const uint32_t state = sj_user_words_row(words, row);
    word.Text(*wordText);
    reading.Text((state & SJ_USER_WORDS_ROW_UNFINISHED) ? *readingText + L"  ·  還沒移除完，請再按一次移除" : *readingText);
    muxa::AutomationProperties::SetName(container, *wordText + L" " + reading.Text());

    std::weak_ptr<MainWindow> weak = weak_from_this();
    muxc::FontIcon icon;
    icon.Glyph(L"\uE74D");
    icon.FontSize(14.0);
    muxc::Button remove;
    muxa::AutomationProperties::SetName(remove, L"移除 " + *wordText);
    muxc::ToolTipService::SetToolTip(remove, winrt::box_value(L"移除"));
    remove.Content(icon);
    remove.IsEnabled((state & SJ_USER_WORDS_ROW_CAN_REMOVE) != 0);
    remove.PreviewKeyDown([weak, row](auto&&, mux::Input::KeyRoutedEventArgs const& e) {
        const auto key = e.Key();
        auto self = weak.lock();
        if (self && (key == winrt::Windows::System::VirtualKey::Space || key == winrt::Windows::System::VirtualKey::Enter)) {
            sj_user_words_key_down(self->m_userWords.get(), row, e.KeyStatus().WasKeyDown ? 1 : 0);
        }
    });
    remove.Click([weak, row](auto&&, auto&&) {
        if (auto self = weak.lock()) {
            self->RemoveUserWord(row);
        }
    });
    place.Child(remove);
    grid.Tag(winrt::box_value(row));
    m_ctrls.uwRows.insert_or_assign(row, PageControls::UserWordsRow{container, remove});
}

void MainWindow::RemoveUserWord(uint64_t row) {
    if (!sj_user_words_remove(m_userWords.get(), row)) {
        return;
    }
    // Its button is about to be switched off. The keyboard waits on the row: from a button that is switched off it would go on to whatever comes next.
    if (auto it = m_ctrls.uwRows.find(row); it != m_ctrls.uwRows.end()) {
        m_ctrls.uwPressed = it->second.container;
        m_ctrls.uwPressed.Focus(mux::FocusState::Programmatic);
    }
    UpdateUserWords();
}

void MainWindow::FocusUserWordsRow(uint64_t row) {
    auto find = [this, row]() {
        auto it = m_ctrls.uwRows.find(row);
        return it == m_ctrls.uwRows.end() ? muxc::Button{nullptr} : it->second.remove;
    };
    m_ctrls.uwList.UpdateLayout(); // the row that came up after a removal may have no container yet
    auto button = find();
    if (!button) {
        for (auto const& item : m_ctrls.uwItems) {
            if (winrt::unbox_value<uint64_t>(item) == row) {
                m_ctrls.uwList.ScrollIntoView(item);
                m_ctrls.uwList.UpdateLayout();
                button = find();
                break;
            }
        }
    }
    if (button) {
        button.Focus(mux::FocusState::Programmatic);
    }
}

// The input method is asked on a thread of its own: it may take seconds to answer.
void MainWindow::StartUserWordsJob() {
    while (SjUserWordsJob* job = sj_user_words_take_job(m_userWords.get())) {
        std::weak_ptr<MainWindow> weak = weak_from_this();
        auto dispatcher = m_dispatcher;
        try {
            std::thread([weak, dispatcher, job]() {
                auto reply = std::make_shared<UserWordsReply>(sj_user_words_run(job));
                dispatcher.TryEnqueue([weak, reply]() {
                    auto self = weak.lock();
                    if (self && self->m_userWords) {
                        sj_user_words_take(self->m_userWords.get(), reply->Release());
                        self->UpdateUserWords();
                    }
                });
            }).detach();
            return;
        } catch (std::system_error const&) {
            // There is no thread for it: the same as no answer.
            sj_user_words_take(m_userWords.get(), sj_user_words_give_up(job));
        }
    }
}

// The user wants to leave the page 自訂詞 for `destination`. True: it is left, and the caller goes there. False: it still waits for a removal or a clearing,
// and UpdateUserWords goes there when that has worked.
bool MainWindow::LeaveUserWords(int destination) {
    m_pendingInAppUpdate = false;
    const bool left = sj_user_words_leave(m_userWords.get()) != 0;
    if (left) {
        m_leaveUserWordsTo.reset();
        if (destination != kCloseWindow) {
            UpdateUserWordsImport(); // an update that was asked for elsewhere leaves the page under an open preview, which goes with it
        }
    } else {
        m_leaveUserWordsTo = destination;
        m_ctrls.uwLeaving.Visibility(mux::Visibility::Visible);
    }
    return left;
}

// Asks what has to be asked before the last button does what it says, if anything.
winrt::fire_and_forget MainWindow::ConfirmUserWords() {
    const auto title = UserWordsText(m_userWords.get(), SJ_USER_WORDS_TEXT_CONFIRM_TITLE);
    if (!title) {
        co_return;
    }
    if (m_dialogOpen || !m_rootGrid.XamlRoot()) {
        sj_user_words_answer(m_userWords.get(), 0);
        co_return;
    }
    m_dialogOpen = true;
    auto weak = weak_from_this();

    muxc::ContentDialog dlg;
    dlg.XamlRoot(m_rootGrid.XamlRoot());
    dlg.Language(L"zh-TW");
    dlg.FontFamily(FontText());
    dlg.Title(winrt::box_value(*title));
    {
        muxc::TextBlock body;
        body.Text(UserWordsText(m_userWords.get(), SJ_USER_WORDS_TEXT_CONFIRM_BODY).value_or(winrt::hstring{}));
        body.FontFamily(FontText());
        body.TextWrapping(mux::TextWrapping::Wrap);
        dlg.Content(body);
    }
    dlg.PrimaryButtonText(UserWordsText(m_userWords.get(), SJ_USER_WORDS_TEXT_CONFIRM_BUTTON).value_or(winrt::hstring{}));
    dlg.CloseButtonText(L"取消");
    dlg.DefaultButton(muxc::ContentDialogButton::Close);

    auto res = muxc::ContentDialogResult::None;
    try {
        res = co_await dlg.ShowAsync();
    } catch (...) {
        // Not shown, or closed with the window: not a yes.
    }
    auto self = weak.lock();
    if (!self) {
        co_return;
    }
    self->m_dialogOpen = false;
    sj_user_words_answer(self->m_userWords.get(), res == muxc::ContentDialogResult::Primary ? 1 : 0);
    self->UpdateUserWords();
}

void MainWindow::AddUserWord() {
    if (!(sj_user_words_state(m_userWords.get()) & SJ_USER_WORDS_CAN_ADD)) {
        return;
    }
    if (m_ctrls.uwAddBtn.FocusState() != mux::FocusState::Unfocused) {
        // It is about to be switched off, and the keyboard would go on to whatever comes next.
        m_ctrls.uwWord.Focus(mux::FocusState::Programmatic);
    }
    const winrt::hstring word = m_ctrls.uwWord.Text();
    const winrt::hstring reading = m_ctrls.uwReading.Text();
    sj_user_words_add(
        m_userWords.get(),
        reinterpret_cast<uint16_t const*>(word.c_str()),
        word.size(),
        reinterpret_cast<uint16_t const*>(reading.c_str()),
        reading.size());
    m_ctrls.uwSentWord = word;
    m_ctrls.uwSentReading = reading;
    UpdateUserWords();
}

void MainWindow::PickUserWordsFile() {
    if (m_pickingUserWords || m_dialogOpen || !m_hwnd || !(sj_user_words_state(m_userWords.get()) & SJ_USER_WORDS_CAN_ADD)) {
        return;
    }
    m_pickingUserWords = true;
    const COMDLG_FILTERSPEC filters[] = {
        {L"詞表（*.tsv、*.csv、*.txt）", L"*.tsv;*.csv;*.txt"},
        {L"所有檔案", L"*.*"},
    };
    CoTaskPath path;
    const Picked picked = PickFile(m_hwnd, L"匯入自訂詞", filters, static_cast<UINT>(std::size(filters)), path);
    m_pickingUserWords = false;
    if (!m_hwnd || picked == Picked::Cancelled) {
        // The window closed while the picker was open, or the user cancelled.
        return;
    }
    if (picked != Picked::File) {
        ShowShuangpinError(L"無法匯入自訂詞", picked == Picked::NoDialog ? L"無法開啟檔案選擇視窗。" : L"無法讀取這個檔案。");
        return;
    }
    if (sj_user_words_import_file(m_userWords.get(), reinterpret_cast<uint16_t const*>(path.p))) {
        PreviewUserWordsImport();
        UpdateUserWords();
    }
}

// Shows what adding the file would do. It is added only by the button of this dialog that says so.
winrt::fire_and_forget MainWindow::PreviewUserWordsImport() {
    if (m_dialogOpen || !m_rootGrid.XamlRoot()) {
        sj_user_words_import_cancel(m_userWords.get());
        co_return;
    }
    m_dialogOpen = true;
    auto weak = weak_from_this();

    auto how = [weak](int) {
        auto self = weak.lock();
        if (!self || !self->m_import.dialog) {
            return;
        }
        // The choices are in the order of SJ_IMPORT_FORMAT_* and SJ_IMPORT_COLS_*.
        sj_user_words_import_how(
            self->m_userWords.get(),
            static_cast<uint32_t>(self->m_import.format.SelectedIndex()),
            static_cast<uint32_t>(self->m_import.columns.SelectedIndex()));
        self->UpdateUserWords();
    };
    auto text = [](wchar_t const* id) {
        muxc::TextBlock tb;
        muxa::AutomationProperties::SetAutomationId(tb, id);
        tb.FontFamily(FontText());
        tb.FontSize(14.0);
        tb.TextWrapping(mux::TextWrapping::Wrap);
        tb.Visibility(mux::Visibility::Collapsed);
        return tb;
    };

    ImportControls c;
    c.format = MakeCombo(357, L"格式", {L"自動", L"TSV", L"CSV"}, 0, how);
    c.format.Header(winrt::box_value(L"格式"));
    c.columns = MakeCombo(358, L"欄位順序", {L"自動", L"讀音在前", L"詞在前"}, 0, how);
    c.columns.Header(winrt::box_value(L"欄位順序"));
    c.looking = muxc::ProgressBar();
    muxa::AutomationProperties::SetAutomationId(c.looking, L"362");
    muxa::AutomationProperties::SetName(c.looking, L"處理中");
    c.looking.IsIndeterminate(true);
    c.summary = text(L"359");
    muxa::AutomationProperties::SetLiveSetting(c.summary, muxap::AutomationLiveSetting::Polite);
    c.note = text(L"360");
    muxa::AutomationProperties::SetLiveSetting(c.note, muxap::AutomationLiveSetting::Polite);
    c.rows = text(L"361");
    c.rows.FontSize(12.0);
    c.rows.Visibility(mux::Visibility::Visible);
    c.rowsScroller = muxc::ScrollViewer();
    c.rowsScroller.MaxHeight(180.0);
    c.rowsScroller.Content(c.rows);

    muxc::StackPanel choices;
    choices.Orientation(muxc::Orientation::Horizontal);
    choices.Spacing(12.0);
    choices.Children().Append(c.format);
    choices.Children().Append(c.columns);

    muxc::StackPanel body;
    body.Spacing(12.0);
    body.MinWidth(400.0);
    body.Children().Append(choices);
    body.Children().Append(c.looking);
    body.Children().Append(c.summary);
    body.Children().Append(c.note);
    body.Children().Append(c.rowsScroller);

    muxc::ContentDialog dlg;
    dlg.XamlRoot(m_rootGrid.XamlRoot());
    dlg.Language(L"zh-TW");
    dlg.FontFamily(FontText());
    dlg.Title(winrt::box_value(L"匯入自訂詞"));
    dlg.Content(body);
    dlg.PrimaryButtonText(L"確認匯入");
    dlg.IsPrimaryButtonEnabled(false);
    dlg.CloseButtonText(L"取消");
    dlg.DefaultButton(muxc::ContentDialogButton::Primary);
    c.dialog = dlg;
    m_import = c;
    UpdateUserWordsImport();

    auto res = muxc::ContentDialogResult::None;
    try {
        res = co_await dlg.ShowAsync();
    } catch (...) {
        // Not shown, or closed with the window: not a yes.
    }
    auto self = weak.lock();
    if (!self) {
        co_return;
    }
    self->m_dialogOpen = false;
    self->m_import = ImportControls{};
    if (res != muxc::ContentDialogResult::Primary || !sj_user_words_import_confirm(self->m_userWords.get())) {
        sj_user_words_import_cancel(self->m_userWords.get());
    }
    self->UpdateUserWords();
}

void MainWindow::UpdateUserWordsImport() {
    if (!m_import.dialog) {
        return;
    }
    SjUserWords* words = m_userWords.get();
    const uint32_t state = sj_user_words_import_state(words);
    if (!(state & SJ_IMPORT_OPEN)) {
        m_import.dialog.Hide(); // the page is left
        return;
    }
    m_import.format.IsEnabled((state & SJ_IMPORT_HAS_FILE) != 0);
    m_import.columns.IsEnabled((state & SJ_IMPORT_HAS_FILE) != 0);
    // Not collapsed: the texts below it would jump with every choice.
    m_import.looking.Opacity((state & SJ_IMPORT_LOOKING) ? 1.0 : 0.0);
    m_import.dialog.IsPrimaryButtonEnabled((state & SJ_IMPORT_CAN_CONFIRM) != 0);
    SayText(m_import.summary, UserWordsText(words, SJ_USER_WORDS_TEXT_IMPORT_SUMMARY).value_or(winrt::hstring{}));
    SayText(m_import.note, UserWordsText(words, SJ_USER_WORDS_TEXT_IMPORT_NOTE).value_or(winrt::hstring{}));
    std::wstring rows;
    for (uint64_t i = 0;; ++i) {
        auto row = UserWordsText(words, SJ_USER_WORDS_TEXT_IMPORT_ROW, i);
        if (!row) {
            break;
        }
        rows += *row;
        rows += L'\n';
    }
    if (auto more = UserWordsText(words, SJ_USER_WORDS_TEXT_IMPORT_MORE)) {
        rows += *more;
    }
    m_import.rows.Text(rows);
    m_import.rowsScroller.Visibility(rows.empty() ? mux::Visibility::Collapsed : mux::Visibility::Visible);
}

// Makes `box` one of the fields for readings; whether it is one now, ReadingKeysBox says.
void MainWindow::TakeReadingKeys(muxc::TextBox const& box) {
    std::weak_ptr<MainWindow> weak = weak_from_this();
    box.GotFocus([weak](auto&&, auto&&) {
        auto self = weak.lock();
        if (!self) {
            return;
        }
        self->UpdateReadingKeys();
        // Catch WinUI 3 / TextInputFramework calling ITfThreadMgr::SetFocus right after GotFocus.
        self->ScheduleHoldReadingKeys();
    });
    box.LostFocus([weak](auto&&, auto&&) {
        if (auto self = weak.lock()) {
            self->HoldReadingKeys();
        }
    });
    // With TSF focused on the disabled document manager, every key arrives here before any input method composes it.
    box.PreviewKeyDown([weak](winrt::Windows::Foundation::IInspectable const& sender, mux::Input::KeyRoutedEventArgs const& e) {
        auto self = weak.lock();
        if (!self) {
            return;
        }
        auto field = sender.as<muxc::TextBox>();
        if (field != self->ReadingKeysBox()) {
            return;
        }
        auto down = [](int vk) { return GetKeyState(vk) < 0; };
        const uint32_t mods = (down(VK_SHIFT) ? SJ_READING_KEY_SHIFT : 0u) |
            (down(VK_CONTROL) || down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN) ? SJ_READING_KEY_OTHER : 0u);
        if (self->TypeReadingKey(field, static_cast<uint32_t>(e.Key()), mods)) {
            e.Handled(true);
        }
    });
}

// The field on this page whose keys type a reading, if there is one now.
muxc::TextBox MainWindow::ReadingKeysBox() {
    if (m_readingKeysLayout >= 0 && m_activePage == kUserWordsPage) {
        return m_ctrls.uwReading;
    }
    if (m_readingKeysLayout >= 0 && m_activePage == kInspectPage && sj_inspect_reading_keys(m_inspect.get())) {
        return m_ctrls.inQuery;
    }
    return nullptr;
}

// Redirects TSF focus to the disabled document manager while the window is active and the keyboard is on that field.
void MainWindow::HoldReadingKeys() {
    auto box = ReadingKeysBox();
    if (!m_windowActive || !box || box.FocusState() == mux::FocusState::Unfocused) {
        sj_ime_pause_release(m_imePause.get());
        return;
    }
    // `this` stays alive as long as m_imePause is.
    sj_ime_pause_hold(
        m_imePause.get(),
        [](void* context) {
            static_cast<MainWindow*>(context)->ScheduleHoldReadingKeys();
        },
        this);
}

void MainWindow::ScheduleHoldReadingKeys() {
    if (m_pauseReassertWaiting || !m_dispatcher) {
        return;
    }
    try {
        std::weak_ptr<MainWindow> weak = weak_from_this();
        m_pauseReassertWaiting = m_dispatcher.TryEnqueue(muxd::DispatcherQueuePriority::High, [weak]() {
            if (auto self = weak.lock()) {
                self->m_pauseReassertWaiting = false;
                self->HoldReadingKeys();
            }
        });
    } catch (...) {
        // Nothing may leave through a COM callback.
    }
}

void MainWindow::UpdateReadingKeys() {
    m_readingKeysLayout = sj_reading_keys_layout();
    if (m_ctrls.inReadingKeys) {
        m_ctrls.inReadingKeys.Visibility(m_readingKeysLayout >= 0 ? mux::Visibility::Visible : mux::Visibility::Collapsed);
        m_ctrls.inQuery.PlaceholderText(ReadingKeysBox() ? kInspectKeysHint : kInspectHint);
    }
    HoldReadingKeys();
}

// Whether the key was one of ours.
bool MainWindow::TypeReadingKey(muxc::TextBox const& box, uint32_t vk, uint32_t mods) {
    const winrt::hstring text = box.Text();
    const int32_t start = box.SelectionStart();
    const bool inside = start > 0 && static_cast<uint32_t>(start) <= text.size();
    uint16_t typed[2] = {};
    const int32_t count = sj_reading_key(
        m_readingKeysLayout,
        vk,
        mods,
        inside ? static_cast<uint16_t>(text[static_cast<uint32_t>(start) - 1]) : uint16_t{0},
        typed);
    if (count > 0) {
        // As typed text, not as a new Text(): Ctrl+Z takes it back.
        box.SelectedText(winrt::hstring(reinterpret_cast<wchar_t const*>(typed), static_cast<uint32_t>(count)));
        box.Select(start + count, 0);
    }
    return count >= 0;
}

// 詞 or 注音 has changed, by whomever.
void MainWindow::SeeReadingFill() {
    if (m_activePage != kUserWordsPage || !m_ctrls.uwWord || !m_ctrls.uwReading) {
        return;
    }
    const winrt::hstring word = m_ctrls.uwWord.Text();
    const winrt::hstring reading = m_ctrls.uwReading.Text();
    const uint32_t what = sj_reading_fill_seen(
        m_readingFill.get(),
        reinterpret_cast<uint16_t const*>(word.c_str()),
        word.size(),
        reinterpret_cast<uint16_t const*>(reading.c_str()),
        reading.size(),
        m_ctrls.uwComposing ? 1 : 0);
    if (what & SJ_READING_FILL_PUT) {
        PutReadingFill();
    }
    if (m_readingFillTimer) {
        m_readingFillTimer.Stop();
    }
    if (!(what & SJ_READING_FILL_WAIT)) {
        return;
    }
    if (!m_readingFillTimer) {
        m_readingFillTimer = m_dispatcher.CreateTimer();
        m_readingFillTimer.Interval(kReadingFillWait);
        m_readingFillTimer.IsRepeating(false);
        std::weak_ptr<MainWindow> weak = weak_from_this();
        m_readingFillTimer.Tick([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->StartReadingFillJob();
            }
        });
    }
    m_readingFillTimer.Start();
}

void MainWindow::PutReadingFill() {
    uint32_t len = 0;
    const uint16_t* p = sj_reading_fill_text(m_readingFill.get(), &len);
    m_ctrls.uwReading.Text(p ? winrt::hstring(std::wstring_view(reinterpret_cast<wchar_t const*>(p), len)) : winrt::hstring{});
    if (len != 0 && m_ctrls.uwReading.FocusState() != mux::FocusState::Unfocused) {
        m_ctrls.uwReading.SelectAll(); // whoever is about to type a reading types over this one
    }
}

// As StartUserWordsJob.
void MainWindow::StartReadingFillJob() {
    SjReadingFillJob* job = sj_reading_fill_take_job(m_readingFill.get());
    if (!job) {
        return;
    }
    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto dispatcher = m_dispatcher;
    try {
        std::thread([weak, dispatcher, job]() {
            auto reply = std::make_shared<ReadingFillReply>(sj_reading_fill_run(job));
            dispatcher.TryEnqueue([weak, reply]() {
                auto self = weak.lock();
                if (self && self->m_readingFill) {
                    self->SeeReadingFill(); // a key that was typed just now may not have been told yet
                    if (sj_reading_fill_take(self->m_readingFill.get(), reply->Release())) {
                        self->PutReadingFill();
                    }
                }
            });
        }).detach();
    } catch (std::system_error const&) {
        // There is no thread for it: the same as no answer.
        sj_reading_fill_reply_free(sj_reading_fill_give_up(job));
    }
}

// docs/spec/windows-tip.md §7.
mux::UIElement MainWindow::BuildPage7Inspect() {
    std::weak_ptr<MainWindow> weak = weak_from_this();

    muxc::StackPanel root;
    root.Padding({32.0, 20.0, 32.0, 32.0});
    root.Spacing(6.0);
    root.MaxWidth(820.0);
    root.HorizontalAlignment(mux::HorizontalAlignment::Stretch);

    root.Children().Append(MakePageTitle(L"詞彙排序查詢"));

    {
        auto box = [weak](wchar_t const* id, wchar_t const* name, wchar_t const* hint) {
            muxc::TextBox tb;
            muxa::AutomationProperties::SetAutomationId(tb, id);
            muxa::AutomationProperties::SetName(tb, name);
            tb.PlaceholderText(hint);
            tb.FontFamily(FontText());
            tb.VerticalAlignment(mux::VerticalAlignment::Center);
            tb.KeyDown([weak](auto&&, mux::Input::KeyRoutedEventArgs const& e) {
                auto self = weak.lock();
                if (self && e.Key() == winrt::Windows::System::VirtualKey::Enter && !e.KeyStatus().WasKeyDown) {
                    e.Handled(true);
                    self->AskInspect();
                }
            });
            return tb;
        };
        m_ctrls.inQuery = box(L"364", L"查詢詞或注音", kInspectHint);
        TakeReadingKeys(m_ctrls.inQuery);
        m_ctrls.inLeft = box(L"365", L"前文", L"前文一兩個字（可不填）");

        muxc::Button askBtn;
        muxa::AutomationProperties::SetAutomationId(askBtn, L"366");
        askBtn.Content(winrt::box_value(L"查詢"));
        askBtn.FontFamily(FontText());
        TryApplyAccentButtonStyle(askBtn);
        askBtn.Click([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->AskInspect();
            }
        });

        muxc::TextBlock more;
        more.Text(
            L"同一個讀音的詞，分數高的排在前面（負數越接近 0 越高）。\n\n"
            L"原始分數：詞庫或自訂詞原來的分數，還沒加上其他規則。\n"
            L"分數：加上選字記憶與其他規則之後，實際用來排序的分數。\n"
            L"記憶強度：你選過這個詞留下的記憶，太久沒用會慢慢變淡。\n"
            L"前文：填了的話，你在同樣前文後面選過的詞也會算進來。\n"
            L"注音鍵：打開後，在查詢框按鍵就是直接打注音，可以指定要查哪個讀音。鍵盤排列是標準或倚天時才有。\n\n"
            L"這裡列的是單獨打這個讀音時的排序。打一整句時還要看前後的詞，結果可能不同。");
        more.FontFamily(FontText());
        more.TextWrapping(mux::TextWrapping::Wrap);
        more.MaxWidth(360.0);
        muxc::Flyout flyout;
        flyout.Content(more);
        muxc::FontIcon icon;
        icon.Glyph(L"\uE946");
        icon.FontSize(14.0);
        muxc::Button infoBtn;
        muxa::AutomationProperties::SetAutomationId(infoBtn, L"367");
        muxa::AutomationProperties::SetName(infoBtn, L"詞彙排序分數的說明");
        infoBtn.Content(icon);
        infoBtn.Flyout(flyout);

        muxcp::ToggleButton keysBtn;
        muxa::AutomationProperties::SetAutomationId(keysBtn, L"370");
        keysBtn.Content(winrt::box_value(L"注音鍵"));
        keysBtn.FontFamily(FontText());
        keysBtn.Margin({8.0, 0.0, 0.0, 0.0}); // goes with it when the layout has no such keys
        muxc::ToolTipService::SetToolTip(keysBtn, winrt::box_value(kInspectKeysHint));
        auto keys = [weak](bool on) {
            auto self = weak.lock();
            if (!self || !self->m_ctrls.inQuery) {
                return;
            }
            sj_inspect_set_reading_keys(self->m_inspect.get(), on ? 1 : 0);
            // Whoever clicks it goes on typing. An input method that was at work there has ended when the keyboard left.
            self->m_ctrls.inQuery.Focus(mux::FocusState::Programmatic);
            self->UpdateReadingKeys();
        };
        keysBtn.Checked([keys](auto&&, auto&&) { keys(true); });
        keysBtn.Unchecked([keys](auto&&, auto&&) { keys(false); });
        m_ctrls.inReadingKeys = keysBtn;

        muxc::Grid question;
        {
            muxc::ColumnDefinition boxColumn;
            boxColumn.Width({1.0, mux::GridUnitType::Star});
            muxc::ColumnDefinition keysColumn;
            keysColumn.Width({1.0, mux::GridUnitType::Auto});
            question.ColumnDefinitions().Append(boxColumn);
            question.ColumnDefinitions().Append(keysColumn);
            muxc::Grid::SetColumn(m_ctrls.inQuery, 0);
            muxc::Grid::SetColumn(keysBtn, 1);
            question.Children().Append(m_ctrls.inQuery);
            question.Children().Append(keysBtn);
        }
        UpdateReadingKeys();

        muxc::Grid line;
        line.ColumnSpacing(8.0);
        const mux::GridLength widths[] = {
            {3.0, mux::GridUnitType::Star}, {2.0, mux::GridUnitType::Star}, {1.0, mux::GridUnitType::Auto}, {1.0, mux::GridUnitType::Auto}};
        const mux::FrameworkElement parts[] = {question, m_ctrls.inLeft, askBtn, infoBtn};
        for (int i = 0; i < 4; ++i) {
            muxc::ColumnDefinition column;
            column.Width(widths[i]);
            line.ColumnDefinitions().Append(column);
            muxc::Grid::SetColumn(parts[i], i);
            line.Children().Append(parts[i]);
        }
        root.Children().Append(MakeCard(line));
    }

    {
        muxc::ProgressBar asking;
        muxa::AutomationProperties::SetAutomationId(asking, L"369");
        muxa::AutomationProperties::SetName(asking, L"處理中");
        asking.IsIndeterminate(true);
        asking.Margin({4.0, 4.0, 4.0, 0.0});
        asking.Visibility(mux::Visibility::Collapsed);
        m_ctrls.inAsking = asking;
        root.Children().Append(asking);

        muxc::TextBlock message;
        muxa::AutomationProperties::SetAutomationId(message, L"368");
        muxa::AutomationProperties::SetLiveSetting(message, muxap::AutomationLiveSetting::Polite);
        message.FontFamily(FontText());
        message.FontSize(14.0);
        message.TextWrapping(mux::TextWrapping::Wrap);
        message.Margin({4.0, 4.0, 4.0, 0.0});
        message.Visibility(mux::Visibility::Collapsed);
        m_ctrls.inMessage = message;
        root.Children().Append(message);

        muxc::StackPanel found;
        found.Spacing(6.0);
        m_ctrls.inFound = found;
        root.Children().Append(found);
    }

    m_ctrls.inCards = m_cardPanels.size();
    m_ctrls.inSubtitles = m_themedSubtitles.size();
    return root;
}

void MainWindow::AskInspect() {
    const winrt::hstring query = m_ctrls.inQuery.Text();
    const winrt::hstring left = m_ctrls.inLeft.Text();
    sj_inspect_ask(
        m_inspect.get(),
        reinterpret_cast<uint16_t const*>(query.c_str()),
        query.size(),
        reinterpret_cast<uint16_t const*>(left.c_str()),
        left.size());
    StartInspectJob();
    ShowInspect();
}

// As StartUserWordsJob.
void MainWindow::StartInspectJob() {
    SjInspectJob* job = sj_inspect_take_job(m_inspect.get());
    if (!job) {
        return;
    }
    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto dispatcher = m_dispatcher;
    try {
        std::thread([weak, dispatcher, job]() {
            auto reply = std::make_shared<InspectReply>(sj_inspect_run(job));
            dispatcher.TryEnqueue([weak, reply]() {
                auto self = weak.lock();
                if (self && self->m_inspect) {
                    // A late one changes nothing, and drawing the page again would fold the rows the user has unfolded.
                    if (sj_inspect_take(self->m_inspect.get(), reply->Release())) {
                        self->ShowInspect();
                    }
                }
            });
        }).detach();
    } catch (std::system_error const&) {
        // There is no thread for it: the same as no answer.
        sj_inspect_take(m_inspect.get(), sj_inspect_give_up(job));
    }
}

void MainWindow::ShowInspect() {
    if (m_activePage != kInspectPage || !m_ctrls.inFound) {
        return;
    }
    SjInspect* inspect = m_inspect.get();
    m_ctrls.inAsking.Visibility(sj_inspect_is_asking(inspect) ? mux::Visibility::Visible : mux::Visibility::Collapsed);
    SayText(m_ctrls.inMessage, InspectText(inspect, SJ_INSPECT_TEXT_MESSAGE).value_or(winrt::hstring{}));

    auto found = m_ctrls.inFound.Children();
    found.Clear();
    m_cardPanels.erase(m_cardPanels.begin() + static_cast<std::ptrdiff_t>(m_ctrls.inCards), m_cardPanels.end());
    m_themedSubtitles.erase(m_themedSubtitles.begin() + static_cast<std::ptrdiff_t>(m_ctrls.inSubtitles), m_themedSubtitles.end());

    for (uint32_t i = 0;; ++i) {
        auto notice = InspectText(inspect, SJ_INSPECT_TEXT_NOTICE, 0, 0, i);
        if (!notice) {
            break;
        }
        muxc::InfoBar bar;
        bar.Severity(muxc::InfoBarSeverity::Informational);
        bar.IsClosable(false);
        bar.FontFamily(FontText());
        bar.Message(*notice);
        bar.IsOpen(true);
        found.Append(bar);
    }

    std::weak_ptr<MainWindow> weak = weak_from_this();
    const uint32_t groups = sj_inspect_groups(inspect);
    if (groups > 0) {
        muxc::TextBlock scoreHint;
        scoreHint.Text(L"同一讀音中，分數越高排越前（負數越接近 0 越高）。");
        scoreHint.FontFamily(FontText());
        scoreHint.FontSize(12.0);
        scoreHint.Margin({4.0, 4.0, 4.0, 0.0});
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { scoreHint.Foreground(br); }
        m_themedSubtitles.push_back(scoreHint);
        found.Append(scoreHint);
    }
    for (uint32_t group = 0; group < groups; ++group) {
        muxc::TextBlock reading;
        reading.Text(InspectText(inspect, SJ_INSPECT_TEXT_READING, group).value_or(winrt::hstring{}));
        reading.FontFamily(FontText());
        reading.FontSize(14.0);
        reading.FontWeight(mut::FontWeights::SemiBold());
        reading.Margin({4.0, 10.0, 4.0, 0.0});
        muxa::AutomationProperties::SetHeadingLevel(reading, muxap::AutomationHeadingLevel::Level2);
        found.Append(reading);

        muxc::StackPanel panel;
        panel.Spacing(10.0);
        const uint32_t rows = sj_inspect_rows(inspect, group);
        const uint32_t first = std::min(rows, kInspectRowsAtFirst);
        ShowInspectRows(panel, group, 0, first);
        if (first < rows) {
            muxc::Button moreBtn;
            moreBtn.Content(winrt::box_value(winrt::hstring(L"再列出 " + std::to_wstring(rows - first) + L" 個")));
            moreBtn.FontFamily(FontText());
            // The answer is still the one these rows are of: another one builds all of them anew, and this button goes.
            moreBtn.Click([weak, panel = winrt::make_weak(panel), group, first, rows](auto&&, auto&&) {
                auto self = weak.lock();
                auto rest = panel.get();
                if (self && rest) {
                    rest.Children().RemoveAtEnd();
                    self->ShowInspectRows(rest, group, first, rows);
                }
            });
            panel.Children().Append(moreBtn);
        }
        found.Append(MakeCard(panel));
    }
}

void MainWindow::ShowInspectRows(muxc::StackPanel const& panel, uint32_t group, uint32_t from, uint32_t to) {
    for (uint32_t row = from; row < to; ++row) {
        panel.Children().Append(MakeInspectRow(group, row));
    }
}

mux::UIElement MainWindow::MakeInspectRow(uint32_t group, uint32_t row) {
    SjInspect* inspect = m_inspect.get();
    auto text = [&](uint32_t which) { return InspectText(inspect, which, group, row).value_or(winrt::hstring{}); };
    auto secondary = [this](muxc::TextBlock const& tb) {
        tb.FontFamily(FontText());
        tb.FontSize(12.0);
        if (auto br = ThemeBrush(L"TextFillColorSecondaryBrush")) { tb.Foreground(br); }
        m_themedSubtitles.push_back(tb);
    };

    muxc::Grid grid;
    grid.ColumnSpacing(12.0);
    const std::pair<mux::GridLength, double> columns[] = {
        {{1.0, mux::GridUnitType::Auto}, 28.0}, {{1.0, mux::GridUnitType::Auto}, 116.0}, {{1.0, mux::GridUnitType::Star}, 0.0}};
    for (auto const& [width, least] : columns) {
        muxc::ColumnDefinition column;
        column.Width(width);
        column.MinWidth(least);
        grid.ColumnDefinitions().Append(column);
    }

    muxc::TextBlock rank;
    rank.Text(text(SJ_INSPECT_TEXT_RANK));
    secondary(rank);
    rank.Margin({0.0, 3.0, 0.0, 0.0});
    muxc::Grid::SetColumn(rank, 0);
    grid.Children().Append(rank);

    muxc::TextBlock word;
    word.Text(text(SJ_INSPECT_TEXT_WORD));
    word.FontFamily(FontText());
    word.FontSize(14.0);
    muxc::Grid::SetColumn(word, 1);
    grid.Children().Append(word);

    std::vector<winrt::hstring> labels{text(SJ_INSPECT_TEXT_SOURCE)};
    for (uint32_t i = 0;; ++i) {
        auto label = InspectText(inspect, SJ_INSPECT_TEXT_BADGE, group, row, i);
        if (!label) {
            break;
        }
        labels.push_back(*label);
    }
    muxc::StackPanel why;
    why.Spacing(4.0);
    for (size_t i = 0; i < labels.size(); i += kInspectLabelsInALine) {
        muxc::StackPanel line;
        line.Orientation(muxc::Orientation::Horizontal);
        line.Spacing(6.0);
        for (size_t k = i; k < std::min(labels.size(), i + kInspectLabelsInALine); ++k) {
            muxc::TextBlock label;
            label.Text(labels[k]);
            label.FontFamily(FontText());
            label.FontSize(12.0);
            muxc::Border badge;
            badge.Padding({6.0, 1.0, 6.0, 2.0});
            badge.CornerRadius({4.0, 4.0, 4.0, 4.0});
            badge.BorderThickness({1.0, 1.0, 1.0, 1.0});
            if (auto bg = ThemeBrush(L"CardBackgroundFillColorDefaultBrush")) { badge.Background(bg); }
            if (auto stroke = ThemeBrush(L"CardStrokeColorDefaultBrush")) { badge.BorderBrush(stroke); }
            m_cardPanels.push_back(badge);
            badge.Child(label);
            line.Children().Append(badge);
        }
        why.Children().Append(line);
    }
    muxc::TextBlock detail;
    detail.Text(text(SJ_INSPECT_TEXT_DETAIL));
    detail.TextWrapping(mux::TextWrapping::Wrap);
    secondary(detail);
    why.Children().Append(detail);
    muxc::Grid::SetColumn(why, 2);
    grid.Children().Append(why);
    return grid;
}

void MainWindow::StartUpdateCheck() {
    if (m_checkingUpdate || !m_dispatcher) {
        return;
    }
    m_checkingUpdate = true;
    UpdateDynamicControls();

    std::weak_ptr<MainWindow> weak = weak_from_this();
    auto dispatcher = m_dispatcher;
    std::thread([weak, dispatcher]() {
        auto result = RunBlockingUpdateCheck();
        dispatcher.TryEnqueue([weak, result = std::move(result)]() {
            auto self = weak.lock();
            if (!self) {
                return;
            }
            self->m_checkingUpdate = false;
            if (result) {
                self->m_state.update.status = result->status;
                self->m_state.update.has_available_version = result->has_available_version;
                self->m_state.update.avail_major = result->avail_major;
                self->m_state.update.avail_minor = result->avail_minor;
                self->m_state.update.avail_patch = result->avail_patch;
                self->m_state.update.status_text = result->status_text;
            } else {
                self->m_state.update.status = "error";
                self->m_state.update.has_available_version = false;
                self->m_state.update.status_text = "更新狀態：檢查更新失敗，請稍後再試。";
            }
            self->UpdateDynamicControls();
        });
    }).detach();
}

void MainWindow::HandleUpdateNowTrigger() {
    if (m_activePage == kUserWordsPage && !LeaveUserWords(kAboutPage)) {
        m_pendingInAppUpdate = true;
        return;
    }
    m_pendingInAppUpdate = false;
    {
        SyncGuard guard(m_syncing);
        m_navView.SelectedItem(m_navItems[kAboutPage]);
    }
    SelectPage(kAboutPage);
    if (!m_updatingInApp) {
        StartInAppUpdate();
    }
}

void MainWindow::StartInAppUpdate() {
    if (m_updatingInApp || !m_dispatcher) {
        return;
    }
    if (!sj_settings_start_in_app_update()) {
        m_inAppUpdate = PollInAppUpdate();
        UpdateDynamicControls();
        return;
    }
    m_updatingInApp = true;
    m_inAppUpdate = PollInAppUpdate();
    UpdateDynamicControls();

    if (!m_updatePollTimer) {
        m_updatePollTimer = m_dispatcher.CreateTimer();
        m_updatePollTimer.Interval(std::chrono::milliseconds(150));
        m_updatePollTimer.IsRepeating(true);
        std::weak_ptr<MainWindow> weak = weak_from_this();
        m_updatePollTimer.Tick([weak](auto&&, auto&&) {
            if (auto self = weak.lock()) {
                self->PollInAppUpdateTick();
            }
        });
    }
    m_updatePollTimer.Start();
}

void MainWindow::CancelInAppUpdate() {
    if (!m_updatingInApp) {
        return;
    }
    sj_settings_cancel_in_app_update();
    PollInAppUpdateTick();
}

void MainWindow::PollInAppUpdateTick() {
    m_inAppUpdate = PollInAppUpdate();
    const bool stillActive =
        m_inAppUpdate.phase == "checking" ||
        m_inAppUpdate.phase == "downloading" ||
        m_inAppUpdate.phase == "verifying" ||
        m_inAppUpdate.phase == "launching";

    if (!stillActive) {
        if (m_updatePollTimer) {
            m_updatePollTimer.Stop();
        }
        m_updatingInApp = false;
        if (m_inAppUpdate.phase == "launched") {
            // S8-SEC-12: close Settings cleanly right after setup.exe launches so in-place upgrade
            // triggers zero FilesInUse prompts for shanjie-settings.exe.
            if (m_window) {
                m_window.Close();
            }
            return;
        }
    }
    UpdateDynamicControls();
}

} // namespace sj
