<script lang="ts">
	import { Select as SelectPrimitive } from "bits-ui";
	import SelectPortal from "./select-portal.svelte";
	import { cn, type WithoutChild } from "$lib/utils.js";
	import type { ComponentProps } from "svelte";
	import type { WithoutChildrenOrChild } from "$lib/utils.js";

	let {
		ref = $bindable(null),
		class: className,
		sideOffset = 4,
		collisionPadding = 8,
		portalProps,
		children,
		preventScroll = false,
		...restProps
	}: WithoutChild<SelectPrimitive.ContentProps> & {
		portalProps?: WithoutChildrenOrChild<ComponentProps<typeof SelectPortal>>;
	} = $props();
</script>

<SelectPortal {...portalProps}>
	<!-- Fork: cap height to available viewport space, remove the broken `h-(--bits-select-anchor-height)`
	     and auto-scrolling chevron buttons so long lists stay on screen and scroll smoothly. -->
	<SelectPrimitive.Content
		bind:ref
		{sideOffset}
		{collisionPadding}
		{preventScroll}
		data-slot="select-content"
		class={cn(
			"bg-popover text-popover-foreground data-open:animate-in data-closed:animate-out data-closed:fade-out-0 data-open:fade-in-0 data-closed:zoom-out-95 data-open:zoom-in-95 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 ring-foreground/5 pointer-events-auto relative isolate z-50 flex max-h-[min(22rem,var(--bits-select-content-available-height))] min-w-36 flex-col overflow-hidden rounded-2xl shadow-2xl ring-1 duration-100 data-[side=inline-start]:slide-in-from-right-2 data-[side=inline-end]:slide-in-from-left-2",
			className
		)}
		{...restProps}
	>
		<SelectPrimitive.Viewport
			class="min-h-0 w-full min-w-(--bits-select-anchor-width) flex-1 overflow-x-hidden overflow-y-auto overscroll-contain p-1 scroll-my-1"
		>
			{@render children?.()}
		</SelectPrimitive.Viewport>
	</SelectPrimitive.Content>
</SelectPortal>

<style>
	/* Restore a thin visible scrollbar inside Select viewports (overrides bits-ui's display:none). */
	:global([data-slot="select-content"] [data-select-viewport]) {
		scrollbar-width: thin !important;
	}
	:global([data-slot="select-content"] [data-select-viewport])::-webkit-scrollbar {
		display: block !important;
		width: 6px;
	}
</style>
