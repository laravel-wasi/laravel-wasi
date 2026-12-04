import { Head, router } from '@inertiajs/react';

interface Props {
    user: { id: number; name: string; email: string };
}

export default function Dashboard({ user }: Props) {
    return (
        <>
            <Head title="Dashboard" />
            <main style={{ maxWidth: 640, margin: '4rem auto', padding: '0 1.5rem' }}>
                <h1>Dashboard</h1>
                <p>
                    Signed in as <strong>{user.name}</strong> ({user.email}).
                </p>
                <button type="button" onClick={() => router.post('/logout')}>
                    Log out
                </button>
            </main>
        </>
    );
}
