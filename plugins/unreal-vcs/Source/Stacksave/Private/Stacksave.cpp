#include "CoreMinimal.h"
#include "AssetRegistry/AssetData.h"
#include "ContentBrowserModule.h"
#include "IContentBrowserSingleton.h"
#include "Misc/MessageDialog.h"
#include "Misc/PackageName.h"
#include "ToolMenus.h"
#include "Async/Async.h"

class FStacksaveModule final : public IModuleInterface
{
    static void Message(const FString& Text)
    {
        FMessageDialog::Open(EAppMsgType::Ok, FText::FromString(Text));
    }

    static void Run(FString Command, bool Selection)
    {
        const FString Program = FPlatformMisc::GetEnvironmentVariable(TEXT("STACK_VCS"));
        const FString Root = FPaths::ConvertRelativePathToFull(FPaths::ProjectDir());
        if (!FPaths::FileExists(Program) || FPaths::IsRelative(Program))
        {
            Message(TEXT("Set STACK_VCS to the absolute path of the vcs executable."));
            return;
        }
        FString Args = FString::Printf(TEXT("-C \"%s\" %s"), *Root, *Command);
        if (Selection)
        {
            TArray<FAssetData> Assets;
            FModuleManager::LoadModuleChecked<FContentBrowserModule>("ContentBrowser").Get().GetSelectedAssets(Assets);
            TSet<FString> Files;
            for (const FAssetData& Asset : Assets)
            {
                FString File;
                if (!FPackageName::DoesPackageExist(Asset.PackageName.ToString(), &File)) continue;
                File = FPaths::ConvertRelativePathToFull(File);
                if (!FPaths::MakePathRelativeTo(File, *Root) || File.StartsWith(TEXT("../")) || File.Contains(TEXT("\"")))
                {
                    Message(TEXT("Selection contains a file outside the project."));
                    return;
                }
                Files.Add(File);
            }
            if (Files.IsEmpty()) { Message(TEXT("Select saved assets in the Content Browser.")); return; }
            for (const FString& File : Files) Args += FString::Printf(TEXT(" \"%s\""), *File);
        }
        Async(EAsyncExecution::ThreadPool, [Program, Args, Command]()
        {
            int32 Code = -1;
            FString Out, Err;
            const bool Started = FPlatformProcess::ExecProcess(*Program, *Args, &Code, &Out, &Err);
            FString Result = Started && Code == 0 ? Out : TEXT("Request failed. Lock ownership is unconfirmed. Offline edits can conflict.\n") + Err;
            if (Result.IsEmpty()) Result = Command + TEXT(" completed.");
            AsyncTask(ENamedThreads::GameThread, [Result]() { Message(Result); });
        });
    }

    void Register()
    {
        FToolMenuOwnerScoped Owner(this);
        UToolMenu* Tools = UToolMenus::Get()->ExtendMenu("LevelEditor.MainMenu.Tools");
        FToolMenuSection& Section = Tools->FindOrAddSection("Stacksave", FText::FromString(TEXT("Stacksave")));
        auto Add = [&Section](const TCHAR* Label, FString Command, bool Selected = false)
        {
            Section.AddMenuEntry(FName(Label), FText::FromString(Label), FText::FromString(Command), FSlateIcon(),
                FUIAction(FExecuteAction::CreateLambda([Command, Selected]() { Run(Command, Selected); })));
        };
        Add(TEXT("Working copy status"), TEXT("status"));
        Add(TEXT("Show studio locks"), TEXT("locks"));
        Add(TEXT("Lock selection"), TEXT("lock"), true);
        Add(TEXT("Release selection"), TEXT("unlock"), true);
        Add(TEXT("Track selection"), TEXT("track"), true);
        Add(TEXT("Submit saved project for review"), TEXT("submit"));
    }

public:
    void StartupModule() override
    {
        UToolMenus::RegisterStartupCallback(FSimpleMulticastDelegate::FDelegate::CreateRaw(this, &FStacksaveModule::Register));
    }
    void ShutdownModule() override
    {
        UToolMenus::UnRegisterStartupCallback(this);
        UToolMenus::UnregisterOwner(this);
    }
};
IMPLEMENT_MODULE(FStacksaveModule, Stacksave)
