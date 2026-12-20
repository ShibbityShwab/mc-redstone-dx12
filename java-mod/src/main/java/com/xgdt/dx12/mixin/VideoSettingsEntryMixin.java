package com.xgdt.dx12.mixin;

import com.xgdt.dx12.gui.Dx12SettingsScreen;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.Button;
import net.minecraft.client.gui.components.OptionsList;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.client.gui.screens.options.OptionsSubScreen;
import net.minecraft.client.gui.screens.options.VideoSettingsScreen;
import net.minecraft.network.chat.Component;
import org.spongepowered.asm.mixin.Mixin;
import org.spongepowered.asm.mixin.Shadow;
import org.spongepowered.asm.mixin.injection.At;
import org.spongepowered.asm.mixin.injection.Inject;
import org.spongepowered.asm.mixin.injection.callback.CallbackInfo;

/**
 * Keeps Minecraft's own Video Settings screen untouched and appends one Redstone Renderer entry
 * at the end of its option list. The button opens our own {@link Dx12SettingsScreen}; none of the
 * vanilla rows, layout, theme or widgets are replaced or restyled.
 */
@Mixin(OptionsSubScreen.class)
public abstract class VideoSettingsEntryMixin {
    @Shadow
    protected OptionsList list;

    @Inject(method = "addContents", at = @At("TAIL"))
    private void redstonerender$appendOwnSettingsEntry(CallbackInfo ci) {
        if (!((Object) this instanceof VideoSettingsScreen)) {
            return;
        }
        Minecraft minecraft = Minecraft.getInstance();
        this.list.addBig(Button.builder(
                Component.translatable("options.redstonerender.open"),
                button -> minecraft.setScreenAndShow(
                    new Dx12SettingsScreen((Screen) (Object) this, minecraft.options)))
            .width(310)
            .build());
    }
}
