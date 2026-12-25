<?php
function excerpt(string $text): string
{
    return substr($text, 0, 80);
}
