using UnrealBuildTool;
public class Stacksave : ModuleRules
{
    public Stacksave(ReadOnlyTargetRules Target) : base(Target)
    {
        PCHUsage = PCHUsageMode.UseExplicitOrSharedPCHs;
        PrivateDependencyModuleNames.AddRange(new[] {
            "Core", "CoreUObject", "Engine", "UnrealEd", "ToolMenus", "Slate", "SlateCore",
            "ContentBrowser", "AssetRegistry"
        });
    }
}
