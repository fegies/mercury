<script lang="ts">
	import UserAvatar from '#lib/components/common/user_avatar.svelte';
	import { LiveStream, provide_live_stream } from '#lib/live.js';
	import type { LayoutProps } from './$types';
	import { AppBar, createToaster, Toast } from '@skeletonlabs/skeleton-svelte';
	import { onDestroy } from 'svelte';
	import { resolve } from '$app/paths';

	let { children, data }: LayoutProps = $props();

	const toaster = createToaster({ placement: 'bottom-end' });

	const stream = new LiveStream();
	stream.start();
	provide_live_stream(stream);

	const off_notification = stream.on_notification((event) => {
		const title = event.title ?? 'an auction';
		const price = event.price != null ? `€${event.price.toFixed(2)}` : null;
		switch (event.type) {
			case 'Outbid':
				toaster.warning({
					title: `Outbid on ${title}`,
					description: price ? `The current price is now ${price}` : undefined
				});
				break;
			case 'Won':
				toaster.success({
					title: `You won ${title}`,
					description: price ? `Winning price: ${price}` : undefined
				});
				break;
			case 'Cancelled':
				toaster.error({
					title: `${title} was cancelled`,
					description: 'The auction was cancelled by an admin.'
				});
				break;
		}
	});

	onDestroy(() => {
		off_notification();
		stream.stop();
	});
</script>

<!-- App Bar -->
<AppBar>
	<AppBar.Toolbar class="grid-cols-[auto_1fr_auto]">
		<AppBar.Lead class="flex flex-wrap items-center gap-3 sm:gap-10">
			<a href={resolve('')} class="card p-3 sm:p-5">
				<strong class="text-xl uppercase">{data.branding}</strong>
			</a>
			<a href={resolve('auctions')} class="card p-3 sm:p-5">Auctions</a>
			{#if data.me?.canStartAuctions}
				<a href={resolve('manage-auctions')} class="card p-3 sm:p-5">Manage Auctions</a>
			{/if}
		</AppBar.Lead>

		<AppBar.Trail>
			<UserAvatar user={data?.me?.userinfo}>
				{#snippet menu()}
					<form method="post" action="/api/logout">
						<button type="submit" class="block w-full cursor-pointer text-left hover:underline">
							Logout
						</button>
					</form>
					<form method="post" action="/api/logout?idp=true">
						<button type="submit" class="block w-full cursor-pointer text-left hover:underline">
							Sign out of SSO
						</button>
					</form>
				{/snippet}
			</UserAvatar>
		</AppBar.Trail>
	</AppBar.Toolbar>
</AppBar>

<div class="container mx-auto mt-10">
	{@render children()}
</div>

<Toast.Group {toaster}>
	{#snippet children(toast)}
		<Toast {toast}>
			<Toast.Message>
				<Toast.Title>{toast.title}</Toast.Title>
				{#if toast.description}
					<Toast.Description>{toast.description}</Toast.Description>
				{/if}
			</Toast.Message>
			{#if toast.closable}
				<Toast.CloseTrigger />
			{/if}
		</Toast>
	{/snippet}
</Toast.Group>
