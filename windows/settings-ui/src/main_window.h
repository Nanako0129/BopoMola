#pragma once

#include "state.h"

namespace sj {

class MainWindow : public std::enable_shared_from_this<MainWindow> {
public:
    static std::shared_ptr<MainWindow> Create(HINSTANCE hInstance);
    ~MainWindow();

    void Show();

    MainWindow(MainWindow const&) = delete;
    MainWindow& operator=(MainWindow const&) = delete;

private:
    explicit MainWindow(HINSTANCE hInstance);
    void Initialize();

    static LRESULT CALLBACK SubclassProc(
        HWND hwnd,
        UINT msg,
        WPARAM wParam,
        LPARAM lParam,
        UINT_PTR uIdSubclass,
        DWORD_PTR dwRefData);

    void SelectPage(int pageIndex);
    void BuildActivePage();
    void FitPageWidth();
    void UpdateDynamicControls();
    void RefreshExternal();
    void ApplyThemeBrushes();

    winrt::Microsoft::UI::Xaml::UIElement BuildPage0General();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage1Candidates();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage2Appearance();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage3Memory();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage4Diagnostics();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage5About();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage6UserWords();
    winrt::Microsoft::UI::Xaml::UIElement BuildPage7Inspect();

    // UI helpers
    winrt::Microsoft::UI::Xaml::Controls::TextBlock MakePageTitle(std::wstring_view text);
    winrt::Microsoft::UI::Xaml::Controls::TextBlock MakeSectionHeader(std::wstring_view text);
    winrt::Microsoft::UI::Xaml::Controls::Border MakeCard(
        winrt::Microsoft::UI::Xaml::UIElement const& content,
        winrt::Microsoft::UI::Xaml::Thickness padding = {16.0, 14.0, 16.0, 14.0});
    winrt::Microsoft::UI::Xaml::Controls::Border MakeSettingCard(
        std::wstring_view title,
        std::wstring_view subtitle,
        winrt::Microsoft::UI::Xaml::UIElement const& rightControl,
        winrt::Microsoft::UI::Xaml::Controls::TextBlock* outSubtitle = nullptr);

    struct ToggleBinding {
        winrt::Microsoft::UI::Xaml::Controls::ToggleSwitch toggle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock stateLabel{nullptr};
    };

    ToggleBinding MakeToggle(
        uint32_t automationId,
        std::wstring_view accessibleName,
        bool isOn,
        std::function<bool(bool)> onChanged);
    ToggleBinding MakeCheckedBoolToggle(
        uint32_t automationId,
        std::wstring_view accessibleName,
        bool& field,
        char const* regValueName,
        std::function<void(bool)> onAfterWrite = nullptr);
    winrt::Microsoft::UI::Xaml::Controls::Border MakeBoolToggleCard(
        std::wstring_view title,
        std::wstring_view subtitle,
        uint32_t automationId,
        bool& field,
        char const* regValueName,
        ToggleBinding* outBinding = nullptr,
        std::function<void(bool)> onAfterWrite = nullptr);
    winrt::Microsoft::UI::Xaml::Controls::ComboBox MakeCombo(
        uint32_t automationId,
        std::wstring_view accessibleName,
        std::vector<std::wstring_view> const& items,
        int selectedIndex,
        std::function<void(int)> onChanged);
    winrt::Microsoft::UI::Xaml::Controls::ComboBox MakeCheckedCombo(
        uint32_t automationId,
        std::wstring_view accessibleName,
        std::vector<std::wstring_view> const& items,
        int selectedIndex,
        std::function<std::optional<int>(int)> onTryChange);
    winrt::Microsoft::UI::Xaml::Controls::CheckBox MakeBitCheckBox(
        uint32_t automationId,
        std::wstring_view label,
        uint32_t& maskField,
        uint8_t bitIndex,
        char const* regValueName,
        std::function<void()> onAfterWrite = nullptr);

    // Page 0 actions
    void RepopulateAppProfiles(std::optional<std::string_view> selectName = std::nullopt);
    void AddAppProfile();
    void ToggleSelectedAppProfile();
    void RemoveSelectedAppProfile();
    void RefreshRunningApps();
    void RepopulateShuangpinCombo();
    void ImportShuangpinFile();

    // 自訂詞: the count on page 3 and page 6. What they show and do is decided behind m_userWords (windows/settings/src/user_words.rs).
    void RefreshUserWords();
    void UpdateUserWords();
    void UpdateUserWordsNotices();
    void UpdateUserWordsRows();
    void FillUserWordsRow(winrt::Microsoft::UI::Xaml::Controls::ContainerContentChangingEventArgs const& args);
    void RemoveUserWord(uint64_t row);
    void FocusUserWordsRow(uint64_t row);
    void StartUserWordsJob();
    bool LeaveUserWords(int destination);
    winrt::fire_and_forget ConfirmUserWords();
    void AddUserWord();
    void PickUserWordsFile();
    winrt::fire_and_forget PreviewUserWordsImport();
    void UpdateUserWordsImport();

    // 詞彙排序查詢, page 7. What it shows is decided behind m_inspect (windows/settings/src/inspect.rs).
    void AskInspect();
    void StartInspectJob();
    void ShowInspect();
    void ShowInspectRows(winrt::Microsoft::UI::Xaml::Controls::StackPanel const& panel, uint32_t group, uint32_t from, uint32_t to);
    winrt::Microsoft::UI::Xaml::UIElement MakeInspectRow(uint32_t group, uint32_t row);

    // The fields for readings: 注音 on page 6, and the question on page 7 with 注音鍵 on. What a key does, and which reading comes by itself, is decided in
    // windows/settings/src/reading_fill.rs.
    void TakeReadingKeys(winrt::Microsoft::UI::Xaml::Controls::TextBox const& box);
    winrt::Microsoft::UI::Xaml::Controls::TextBox ReadingKeysBox();
    void HoldReadingKeys();
    void ScheduleHoldReadingKeys();
    void UpdateReadingKeys();
    bool TypeReadingKey(winrt::Microsoft::UI::Xaml::Controls::TextBox const& box, uint32_t vk, uint32_t mods);
    void SeeReadingFill();
    void PutReadingFill();
    void StartReadingFillJob();

    // Async dialogs & background tasks
    winrt::fire_and_forget RunClearLearningFlow();
    winrt::fire_and_forget RunDiagPreviewFlow();
    winrt::fire_and_forget ShowShuangpinError(winrt::hstring title, winrt::hstring message);
    void SetCtrlPunctMode(uint8_t choice);
    void SetBacktickKey(uint8_t choice);
    void KeepMarksReachable();
    void StartUpdateCheck();
    void StartInAppUpdate();
    void CancelInAppUpdate();
    void PollInAppUpdateTick();
    void HandleUpdateNowTrigger();

    HINSTANCE m_hInstance = nullptr;
    HWND m_hwnd = nullptr;
    UINT m_updateNowMsg = 0;
    winrt::Microsoft::UI::Dispatching::DispatcherQueue m_dispatcher{nullptr};
    winrt::Microsoft::UI::Dispatching::DispatcherQueueTimer m_updatePollTimer{nullptr};
    winrt::Microsoft::UI::Xaml::Window m_window{nullptr};
    winrt::Microsoft::UI::Xaml::Controls::Grid m_rootGrid{nullptr};
    winrt::Microsoft::UI::Xaml::Controls::NavigationView m_navView{nullptr};
    winrt::Microsoft::UI::Xaml::Controls::ScrollViewer m_pageScroller{nullptr};
    std::array<winrt::Microsoft::UI::Xaml::Controls::NavigationViewItem, 6> m_navItems{
        nullptr, nullptr, nullptr, nullptr, nullptr, nullptr};

    AppState m_state;
    InAppUpdateProgress m_inAppUpdate;
    UserWordsPtr m_userWords;
    InspectPtr m_inspect;
    ReadingFillPtr m_readingFill;
    ImePausePtr m_imePause;
    // A deferred HoldReadingKeys() re-assert is already queued on m_dispatcher.
    bool m_pauseReassertWaiting = false;
    bool m_windowActive = true;
    // Runs while a word waits to be looked up for its reading.
    winrt::Microsoft::UI::Dispatching::DispatcherQueueTimer m_readingFillTimer{nullptr};
    // sj_reading_keys_layout, as of the last UpdateReadingKeys.
    int32_t m_readingKeysLayout = -1;
    // Where the user wants to go from page 6 while it still waits for something: a page, or kCloseWindow.
    std::optional<int> m_leaveUserWordsTo;
    int m_activePage = -1;
    bool m_syncing = false;
    bool m_checkingUpdate = false;
    bool m_updatingInApp = false;
    // Set when HandleUpdateNowTrigger() had to defer leaving kUserWordsPage until an in-flight user-words op finishes.
    bool m_pendingInAppUpdate = false;
    bool m_dialogOpen = false;
    bool m_importingShuangpin = false;
    bool m_pickingUserWords = false;
    // Set when "恢復預設" could not delete every custom scheme file: keeps the reset button enabled for a retry.
    bool m_shuangpinResetIncomplete = false;
    bool m_subclassed = false;

    // The dialog of a file of words, while it is open.
    struct ImportControls {
        winrt::Microsoft::UI::Xaml::Controls::ContentDialog dialog{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox format{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox columns{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ProgressBar looking{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock summary{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock note{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ScrollViewer rowsScroller{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock rows{nullptr};
    } m_import;

    // Theme-tracked elements for the currently built page
    std::vector<winrt::Microsoft::UI::Xaml::Controls::Border> m_cardPanels;
    std::vector<winrt::Microsoft::UI::Xaml::Controls::Border> m_themedDividers;
    std::vector<winrt::Microsoft::UI::Xaml::Controls::TextBlock> m_themedSubtitles;

    // Live control references for the active page (cleared on page switch)
    struct PageControls {
        void Reset() { *this = PageControls{}; }

        // Page 0
        winrt::Microsoft::UI::Xaml::Controls::ComboBox punctLayoutCombo{nullptr};
        int punctLayoutComboMode = -1;
        winrt::Microsoft::UI::Xaml::Controls::TextBlock punctSubtitle{nullptr};
        // The key-habit details (docs/spec/keys-and-composition.md 4.1.5).
        winrt::Microsoft::UI::Xaml::Controls::ComboBox shiftPunctCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock shiftPunctSubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox ctrlPunctCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock ctrlPunctSubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox backtickCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock backtickSubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox shiftLetterCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock shiftLetterSubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox spaceBehaviorCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock spaceBehaviorSubtitle{nullptr};
        ToggleBinding shiftEnterCommitOnlyToggle{};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock shiftEnterCommitOnlySubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox userWordMarkingCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock userWordMarkingSubtitle{nullptr};
        ToggleBinding halfPunctToggle{};
        winrt::Microsoft::UI::Xaml::Controls::Button halfPunctResetBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock etenNote{nullptr};
        std::vector<std::pair<uint8_t, winrt::Microsoft::UI::Xaml::Controls::CheckBox>> halfPunctChecks;
        winrt::Microsoft::UI::Xaml::Controls::ComboBox appInputCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox appModeCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock appHint{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ListView appList{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button appToggleBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button appRemoveBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Border shuangpinCard{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox shuangpinCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button shuangpinResetBtn{nullptr};

        // Page 1
        ToggleBinding candidateForwardToggle{};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock candidateForwardSubtitle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox selectionKeysCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock selectionKeysSubtitle{nullptr};
        ToggleBinding browserFirstToggle{};
        ToggleBinding abbrevToggle{};
        ToggleBinding englishToggle{};
        ToggleBinding engRawPreeditToggle{};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock engRawPreeditSubtitle{nullptr};
        ToggleBinding engLowerFirstToggle{};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock engLowerFirstSubtitle{nullptr};
        ToggleBinding engRevGuardToggle{};
        ToggleBinding engKeyOrderToggle{};
        ToggleBinding engOverwriteToggle{};
        winrt::Microsoft::UI::Xaml::Controls::ToggleSwitch shiftToggle{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox shiftSide{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock shiftConflictNote{nullptr};
        ToggleBinding rerankToggle{};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox rerankLevelCombo{nullptr};
        std::array<winrt::Microsoft::UI::Xaml::Controls::CheckBox, 4> fuzzySoundChecks{
            nullptr, nullptr, nullptr, nullptr};
        winrt::Microsoft::UI::Xaml::Controls::CheckBox fuzzyAdjacentCheck{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::CheckBox fuzzyOneSymCheck{nullptr};

        // Page 3
        winrt::Microsoft::UI::Xaml::Controls::TextBlock memoryStatus{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock userWordsSummary{nullptr};

        // Page 4
        ToggleBinding diagLogToggle{};
        winrt::Microsoft::UI::Xaml::Controls::Button diagCopyBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock diagFeedback{nullptr};

        // Page 5
        ToggleBinding autoCheckToggle{};
        ToggleBinding notifyToggle{};
        winrt::Microsoft::UI::Xaml::Controls::ComboBox intervalCombo{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock updateStatus{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button checkNowBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button downloadBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ProgressBar updateProgress{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button updateCancelBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::HyperlinkButton updateFallbackLink{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock updateInAppNote{nullptr};

        // Page 6
        winrt::Microsoft::UI::Xaml::Controls::StackPanel uwNotices{nullptr};
        // What uwNotices shows: the text of each notice and its button (0: none), and those buttons.
        std::vector<std::pair<winrt::hstring, uint32_t>> uwNoticesShown;
        std::vector<winrt::Microsoft::UI::Xaml::Controls::Button> uwNoticeButtons;
        winrt::Microsoft::UI::Xaml::Controls::TextBox uwSearch{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Border uwListCard{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ListView uwList{nullptr};
        // The items of uwList: the numbers of the rows, boxed.
        winrt::Windows::Foundation::Collections::IObservableVector<winrt::Windows::Foundation::IInspectable> uwItems{nullptr};
        struct UserWordsRow {
            winrt::Microsoft::UI::Xaml::Controls::Primitives::SelectorItem container{nullptr};
            winrt::Microsoft::UI::Xaml::Controls::Button remove{nullptr};
        };
        // The rows that have a container now.
        std::map<uint64_t, UserWordsRow> uwRows;
        winrt::Microsoft::UI::Xaml::Controls::TextBlock uwPlaceholder{nullptr};
        // The row whose 移除 was pressed last. The keyboard is on it, unless the user has gone on to something else.
        winrt::Microsoft::UI::Xaml::Controls::Primitives::SelectorItem uwPressed{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ProgressBar uwLeaving{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock uwMessage{nullptr};
        bool uwMessageIsError = false;
        winrt::Microsoft::UI::Xaml::Controls::Button uwClearBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Border uwEntryCard{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBox uwWord{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBox uwReading{nullptr};
        // What was in the two boxes when 加入 was clicked last, until it is added.
        winrt::hstring uwSentWord;
        winrt::hstring uwSentReading;
        // An input method is at work in uwWord.
        bool uwComposing = false;
        winrt::Microsoft::UI::Xaml::Controls::Button uwAddBtn{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Button uwImportBtn{nullptr};

        // Page 7
        winrt::Microsoft::UI::Xaml::Controls::TextBox inQuery{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::Primitives::ToggleButton inReadingKeys{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBox inLeft{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::ProgressBar inAsking{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::TextBlock inMessage{nullptr};
        winrt::Microsoft::UI::Xaml::Controls::StackPanel inFound{nullptr};
        // How many of m_cardPanels and m_themedSubtitles are of the page itself; those after them are of inFound.
        size_t inCards = 0;
        size_t inSubtitles = 0;
    } m_ctrls;
};

} // namespace sj
