import { Head, Link } from '@inertiajs/react';

interface Props {
    name: string;
    laravelVersion: string;
}

export default function Welcome({ name, laravelVersion }: Props) {
    return (
        <>
            <Head title="Welcome" />
            <main style={{ maxWidth: 640, margin: '4rem auto', padding: '0 1.5rem' }}>
                <h1>{name}</h1>
                <p>Laravel for Rust ({laravelVersion}) running on WebAssembly.</p>
                <nav style={{ display: 'flex', gap: '1rem', marginTop: '1.5rem' }}>
                    <Link href="/login">Log in</Link>
                    <Link href="/register">Register</Link>
                    <Link href="/dashboard">Dashboard</Link>
                </nav>
            </main>
        </>
    );
}
